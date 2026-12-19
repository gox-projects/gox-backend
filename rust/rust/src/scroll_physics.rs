//! 滚动手感物理模型（Rust 移植）。语义逐行对齐 gox-core/runtime/scene/scroll_physics.go。
//! 惯性滑行 fling（指数衰减 + 解析积分）+ 边界橡皮筋 rubber-band，纯逻辑无渲染依赖。

/// 惯性滑行：速度按指数衰减，位移用解析积分，帧率无关。
///   v(t) = v0·e^(-t/τ)
///   x(t) = from + v0·τ·(1 - e^(-t/τ))
#[derive(Clone, Copy, Debug)]
pub struct FlingMotion {
    from: f32,
    v0: f32,
    tau: f32,
    start_s: f64,
}

/// iOS 风格减速时间常数（秒）。v0·tau 是一次轻扫的总滑行距离。
pub const DEFAULT_FLING_TAU: f32 = 0.33;
const FLING_STOP_VEL: f32 = 8.0;

impl FlingMotion {
    pub fn new(from: f32, v0: f32, tau: f32, start_s: f64) -> Self {
        let tau = if tau <= 0.0 { DEFAULT_FLING_TAU } else { tau };
        FlingMotion { from, v0, tau, start_s }
    }

    /// 返回 (位置, 速度, 是否已静止)。静止后固定在渐近终点。
    pub fn sample(&self, now_s: f64) -> (f32, f32, bool) {
        let mut t = now_s - self.start_s;
        if t < 0.0 { t = 0.0; }
        let decay = (-t / self.tau as f64).exp() as f32;
        let v = self.v0 * decay;
        if v.abs() < FLING_STOP_VEL {
            return (self.from + self.v0 * self.tau, 0.0, true);
        }
        let pos = self.from + self.v0 * self.tau * (1.0 - decay);
        (pos, v, false)
    }
}

/// 橡皮筋饱和系数（相对视口尺寸）。
pub const RUBBER_CONSTANT: f32 = 0.55;

/// 把越界位移 x（px，正值）压缩为显示位移：(c·x)/(c+x)，c=RUBBER_CONSTANT·extent。
/// x<=0 返回 0；extent<=0 时按 1 处理避免除零。
pub fn rubber_band(x: f32, extent: f32) -> f32 {
    if x <= 0.0 { return 0.0; }
    let extent = if extent <= 0.0 { 1.0 } else { extent };
    let c = RUBBER_CONSTANT * extent;
    (c * x) / (c + x)
}

// ---- 单容器滚动惯性状态机（纯逻辑，Renderer 仅做写回） ----

/// 滚轮速度增益：delta_px 转成初速度的系数（px/s per px）。
/// 一次 40px 的滚轮跳变 → 初速 40*12=480px/s → 惯性滑行约 480*0.33≈158px。
const FLING_GAIN: f32 = 12.0;
/// 初速上限，防止连续快速滚轮叠加出失控速度。
const FLING_MAX_VEL: f32 = 6000.0;
/// 越界方向专用衰减常数：内容已被拉到边界外时，惯性不能再按正常 tau 拖 2 秒
/// 才停（否则橡皮筋空白一直饱和、回弹迟迟不触发）。用更短的 tau 让越界冲量
/// 快速耗尽、尽早进入 smooth 回弹；界内滑行仍用 DEFAULT_FLING_TAU，手感不变。
const OVERSCROLL_TAU: f32 = 0.05;

/// 单个滚动容器的惯性状态。
///
/// 语义：滚轮 delta 立即加到 pos（即时跟手），同时把速度记入 fling；随后每帧
/// `tick` 用解析解推进惯性。pos 允许越过 [min,max]（over-scroll），写回显示值时
/// 越界部分经 `rubber_band` 压缩；`tick` 末尾若速度衰减到静止且仍越界，则用
/// 弹簧把 pos 拉回最近边界，形成回弹。
#[derive(Clone, Debug)]
pub struct ScrollFling {
    pos: f32,
    vel: f32,
    min: f32,
    max: f32,
    extent: f32,
    last_s: f64,
    /// 回弹弹簧：Some((motion, target))，越界回位期间生效。
    rebound: Option<(super::spring::SpringMotion, f32)>,
}

impl ScrollFling {
    pub fn new(pos: f32, min: f32, max: f32, extent: f32, now_s: f64) -> Self {
        ScrollFling { pos, vel: 0.0, min, max, extent, last_s: now_s, rebound: None }
    }

    /// 更新边界/视口（场景帧到达后调用），不改变位置。
    pub fn set_bounds(&mut self, min: f32, max: f32, extent: f32) {
        self.min = min;
        self.max = max;
        self.extent = extent;
    }

    pub fn is_active(&self) -> bool {
        self.vel.abs() >= FLING_STOP_VEL || self.rebound.is_some()
    }

    /// 越界位置硬上限：相对视口高 extent 的倍数。
    /// 橡皮筋显示值在越界约 extent 时已接近饱和（rubber_band(extent)≈0.35·extent），
    /// 再往外的 pos 只会被压缩成几乎相同的显示值，却会拖慢回弹、让反向滚要先
    /// 抵消一大段不可见的越界位移（表现为"一直滚没反应、滚很久才动一下"）。
    const OVERSCROLL_CLAMP: f32 = 1.0;

    /// 滚轮冲量：delta_px（px，向下为正）立即改 pos，并叠加到惯性速度。
    pub fn kick(&mut self, delta_px: f32, now_s: f64) {
        // 先把上一帧到现在的惯性推进到"当下"，保证速度连续。
        self.advance(now_s);
        let impulse = delta_px * FLING_GAIN;
        // 反向滚：旧惯性方向与新冲量相反时，不能用累加——连续同向滚到底会把 vel
        // 顶到 1200+，反向一次 -40 只减 480 仍为正，表现为"反向滚没反应/还往下冲"。
        // 直接以本次冲量作为新速度，让反向第一下就跟手、且不会冲出一大屏。
        if self.vel != 0.0 && impulse != 0.0 && impulse.is_sign_negative() != self.vel.is_sign_negative() {
            self.vel = impulse;
        } else {
            self.vel = (self.vel + impulse).clamp(-FLING_MAX_VEL, FLING_MAX_VEL);
        }
        self.pos += delta_px;
        // 反向滚且处于越界区：把不可见的深越界位移一次性收回，让橡皮筋显示值
        // 立即跟着回移（否则 pos 停在饱和区，反向要滚好几下画面才动）。
        if self.pos > self.max && delta_px < 0.0 {
            let over = self.pos - self.max;
            self.pos = self.max + over * 0.2;
        } else if self.pos < self.min && delta_px > 0.0 {
            let over = self.min - self.pos;
            self.pos = self.min - over * 0.2;
        }
        self.pos = self.clamp_overscroll(self.pos);
        self.rebound = None; // 用户再次滚动，取消回弹（速度连续）。
        self.last_s = now_s;
    }

    /// 把内部状态推进到 now_s（不改显示值）。
    fn advance(&mut self, now_s: f64) {
        let dt = (now_s - self.last_s).max(0.0) as f32;
        if dt <= 0.0 {
            return;
        }
        if let Some((motion, _target)) = self.rebound {
            let (p, _v, settled) = motion.sample(now_s);
            if settled {
                self.pos = self.clamp_to_bounds(p);
                self.vel = 0.0;
                self.rebound = None;
            } else {
                self.pos = p;
            }
        } else {
            // 指数衰减位移：pos += v*tau*(1-e^(-dt/tau))；v 同步衰减。
            // 越界方向（继续把内容往边界外推）用短 tau 快速耗尽冲量，让回弹
            // 尽早触发；界内与回弹方向仍用正常 tau，滚动手感不变。
            let outward = (self.pos > self.max && self.vel > 0.0)
                || (self.pos < self.min && self.vel < 0.0);
            let tau = if outward { OVERSCROLL_TAU } else { self.pos_tau() };
            let decay = (-dt / tau).exp();
            self.pos += self.vel * tau * (1.0 - decay);
            self.vel *= decay;
            if self.vel.abs() < FLING_STOP_VEL {
                self.vel = 0.0;
            }
            // 惯性也可能把 pos 推到越界深处，同样夹紧（回弹分支目标是界内，无需）。
            self.pos = self.clamp_overscroll(self.pos);
        }
        self.last_s = now_s;
    }

    fn pos_tau(&self) -> f32 { DEFAULT_FLING_TAU }

    fn clamp_to_bounds(&self, p: f32) -> f32 {
        p.max(self.min).min(self.max)
    }

    /// 把越界位置限制在边界 ±extent 内（显示值在此已饱和，再远无收益且拖慢回弹/反向）。
    fn clamp_overscroll(&self, p: f32) -> f32 {
        let over = self.extent * Self::OVERSCROLL_CLAMP;
        p.min(self.max + over).max(self.min - over)
    }

    /// 每帧推进并返回当前应写回 scroll-top 的显示值（含橡皮筋压缩）。
    pub fn tick(&mut self, now_s: f64) -> f32 {
        self.advance(now_s);
        // 惯性已停且仍越界 → 启动回弹。
        if self.rebound.is_none() && self.vel == 0.0 {
            let target = self.clamp_to_bounds(self.pos);
            if (self.pos - target).abs() > 0.5 {
                let spec = super::spring::preset("smooth").unwrap();
                let motion = super::spring::SpringMotion::new(spec, self.pos, target, 0.0, now_s);
                self.rebound = Some((motion, target));
                return self.rubber_display(self.pos);
            }
        }
        self.rubber_display(self.pos)
    }

    /// 越界压缩：上限越界向下压、下限越界向上压，界内原样。
    fn rubber_display(&self, p: f32) -> f32 {
        if p > self.max {
            self.max + rubber_band(p - self.max, self.extent)
        } else if p < self.min {
            self.min - rubber_band(self.min - p, self.extent)
        } else {
            p
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fling_monotonic_and_stops() {
        let m = FlingMotion::new(0.0, 1000.0, 0.33, 0.0);
        let (p, v, settled) = m.sample(3.0);
        assert!(settled);
        assert!((p - 330.0).abs() < 1e-3, "渐近终点 {}", p);
        assert_eq!(v, 0.0);
    }

    #[test]
    fn fling_interruptible() {
        let m = FlingMotion::new(0.0, 1000.0, 0.33, 0.0);
        let (p1, v1, _) = m.sample(0.15);
        let m2 = FlingMotion::new(p1, v1, 0.33, 0.15);
        let (p2, v2, _) = m2.sample(0.15);
        assert!((p1 - p2).abs() < 1e-5 && (v1 - v2).abs() < 1e-5);
    }

    #[test]
    fn rubber_band_saturates() {
        let c = 0.55 * 600.0;
        assert_eq!(rubber_band(-10.0, 600.0), 0.0);
        let got = rubber_band(100.0, 600.0);
        assert!((got - (c * 100.0) / (c + 100.0)).abs() < 1e-4);
        assert!(rubber_band(10000.0, 600.0) <= c + 1e-3);
    }

    #[test]
    fn fling_state_coasts_then_stops_in_bounds() {
        let mut s = ScrollFling::new(0.0, 0.0, 2000.0, 600.0, 0.0);
        s.kick(40.0, 0.0); // 初速 480px/s，pos=40
        assert!(s.is_active());
        let mut last = 0.0f32;
        for i in 1..=200 {
            last = s.tick(i as f64 * 0.016);
        }
        assert!(!s.is_active(), "最终应静止");
        assert!(last > 100.0 && last <= 2000.0, "应惯性滑行一段且在界内: {}", last);
    }

    #[test]
    fn fling_state_rubber_band_and_rebound() {
        // 内容很短（max=100），大力上滚越过下边界 → 应橡皮筋压缩后回弹到界内。
        let mut s = ScrollFling::new(50.0, 0.0, 100.0, 600.0, 0.0);
        s.kick(600.0, 0.0); // 越界冲量
        let over = s.tick(0.0);
        assert!(over > 100.0, "越界应显示橡皮筋位移: {}", over);
        // 越界方向有独立阻尼：惯性快速耗尽、回弹及时触发。
        // 旧实现越界按正常 tau 拖 2 秒多才回弹，这里要求 2 秒内已贴边静止。
        let mut last = over;
        let mut settled_t = -1.0f64;
        for i in 1..=125 {
            let t = i as f64 * 0.016;
            last = s.tick(t);
            if !s.is_active() {
                settled_t = t;
                break;
            }
        }
        assert!(settled_t > 0.0 && settled_t <= 2.0, "回弹应在 2s 内完成，实际={:.2}s", settled_t);
        assert!((last - 100.0).abs() < 1.0, "应回弹到 max: {}", last);
    }

    #[test]
    fn continuous_kick_overscroll_stays_clamped_and_reverses_promptly() {
        // 复现"到底后继续滚、再反向滚很久没反应"：连续同向滚轮不能让 pos
        // 无限累积到越界深处（旧实现 pos 冲到 1200+，反向要抵消一大段不可见位移）。
        let mut s = ScrollFling::new(0.0, 0.0, 100.0, 200.0, 0.0);
        let mut t = 0.0f64;
        for _ in 0..30 {
            s.kick(40.0, t);
            s.tick(t);
            t += 0.016;
        }
        let cap = 100.0 + ScrollFling::OVERSCROLL_CLAMP * 200.0;
        assert!(s.pos <= cap + 0.5, "越界 pos 必须被夹紧到 {:.0}，实际 {:.1}", cap, s.pos);
        // 反向一次冲量后，pos 应从 clamp 上限明显下降（不再需要先抵消一大段）。
        let before = s.pos;
        s.kick(-40.0, t);
        assert!(s.pos < before - 30.0, "反向一次应立即使 pos 明显回移: {:.1}->{:.1}", before, s.pos);
    }

    #[test]
    fn reverse_from_deep_overscroll_returns_promptly() {
        // 复现用户反馈："滚一下马上滚动条就不见了，然后像有 bug"。
        // 真实窗口观测：滚到底后反向滚，scroll-top 写回值长期停在深越界区
        // （rubber 饱和、内容被上移出视口 → 剧集区空白），滚动条随之淡出。
        // 反向滚轮必须能快速消耗不可见的越界位移，让内容回到视口。
        let mut s = ScrollFling::new(712.0, 0.0, 712.0, 260.0, 0.0);
        let mut t = 0.0f64;
        for _ in 0..12 {
            s.kick(40.0, t);
            s.tick(t);
            t += 0.016;
        }
        let deep = s.tick(t);
        eprintln!("[DBG] deep pos={:.1} vel={:.1} display={:.1}", s.pos, s.vel, deep);
        s.kick(-40.0, t);
        let back = s.tick(t);
        eprintln!("[DBG] after reverse pos={:.1} vel={:.1} display={:.1}", s.pos, s.vel, back);
        assert!(
            back < deep - 10.0,
            "反向滚应立即使显示回移: {:.1} -> {:.1}", deep, back
        );
        assert!(
            back <= 712.0 + 60.0,
            "反向滚后不应长期停在深越界空白: {:.1}", back
        );
    }

    #[test]
    fn kick_cancels_rebound_with_continuous_velocity() {
        let mut s = ScrollFling::new(150.0, 0.0, 100.0, 600.0, 0.0);
        // 小速度冲量让惯性迅速停下；逐帧推进直到捕捉到回弹态。
        s.kick(8.0, 0.0);
        let mut hit_t = 0.0f64;
        for i in 1..=200 {
            let t = i as f64 * 0.016;
            s.tick(t);
            if s.rebound.is_some() {
                hit_t = t;
                break;
            }
        }
        assert!(s.rebound.is_some(), "应进入回弹态: pos={}", s.pos);
        s.kick(-30.0, hit_t); // 用户反向滚动
        assert!(s.rebound.is_none(), "再次滚动应取消回弹");
        assert!(s.vel < 0.0, "反向滚动速度应为负: {}", s.vel);
    }
}
