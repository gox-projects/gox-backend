# workflows-test/ —— CI 配置暂存/对照目录（非生效路径）

GitHub Actions 只读取仓库根目录的 `.github/workflows/`，**本目录不会被 CI 执行**。

架构整改阶段 1（P0-10）：此前 `.github/workflows/release.yml`（104 行，仅桌面三平台）
与本目录 `release.yml`（180 行，含 Android 双架构）内容分叉，导致 Android 静态库
从未在 CI 构建，且开发者误以为测试版配置正在运行。

现状（阶段 1 整改结果）：本目录 `release.yml`（180 行，含 Android 双架构）是准备好的
完整版本，但**尚未推送到生效路径**——当前 OAuth token 缺少 `workflow` scope，
GitHub 拒绝对 `.github/workflows/release.yml` 的更新（错误：refusing to allow an
OAuth App to create or update workflow without `workflow` scope）。需由具备 workflow
权限的账号执行 `cp workflows-test/release.yml .github/workflows/release.yml` 并提交。

维护规则：
1. **生效的唯一来源是 `.github/workflows/release.yml`**；
2. 修改 CI 时直接改生效路径，随后 `cp .github/workflows/release.yml workflows-test/release.yml`
   同步到此处作对照；
3. 提交前用 `diff -q .github/workflows/release.yml workflows-test/release.yml` 校验一致；
4. 不要把本目录当作"先在测试版调试、以后再启用"——它没有生效机制，只会造成分叉。
