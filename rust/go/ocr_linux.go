package rustbackend

// Linux OCR：调用本地 tesseract（TSV 输出含单词级 bbox 与置信度）。
//
// 识别前做轻量预处理（最近邻 2x 放大，保留锐利笔画），并把 PNG 经 stdin 直接喂给
// tesseract，避免临时文件与磁盘 IO；配合 preserve_interword_spaces=1 减少混排粘连。
// 注意：不做双线性模糊与对比度拉伸——实测两者都会糊掉小字笔画导致识别率骤降。
// 先跑 --psm 6（规整块），置信度不足时再跑 --psm 11（稀疏文本）取更优结果。
// 放大后的 bbox 会按比例缩回原图坐标，保证上层几何命中/打码口径不变。

import (
	"bytes"
	"encoding/csv"
	"errors"
	"image"
	"image/png"
	"os/exec"
	"strconv"
	"strings"
)

const (
	ocrUpscale      = 2    // 放大倍数：小字识别率显著提升，代价可控
	ocrMaxDimension = 4096 // 放大后单边上限，避免超大图拖慢
)

func platformOCR(img image.Image, lang string) (OCRResult, error) {
	bin, err := exec.LookPath("tesseract")
	if err != nil {
		return OCRResult{}, errors.New("未安装 tesseract，无法进行本地 OCR")
	}
	pre, scale := preprocessOCRImage(img)
	var buf bytes.Buffer
	if err := png.Encode(&buf, pre); err != nil {
		return OCRResult{}, err
	}
	// 先试 psm 6（单块规整文本），质量不足时回退 psm 11（稀疏文本）。
	res, err := runTesseractTSV(bin, buf.Bytes(), lang, "6")
	if err != nil {
		return OCRResult{}, err
	}
	if ocrScore(res) < 60 {
		if alt, err2 := runTesseractTSV(bin, buf.Bytes(), lang, "11"); err2 == nil && ocrScore(alt) > ocrScore(res) {
			res = alt
		}
	}
	scaleOCRResult(&res, scale)
	return res, nil
}

// runTesseractTSV 通过 stdin 传 PNG、stdout 收 TSV，不产生临时文件。
// preserve_interword_spaces=1 让英文词间距保留，减少混排粘连。
func runTesseractTSV(bin string, pngData []byte, lang, psm string) (OCRResult, error) {
	cmd := exec.Command(bin, "stdin", "stdout", "-l", lang, "--psm", psm,
		"-c", "preserve_interword_spaces=1", "tsv")
	cmd.Stdin = bytes.NewReader(pngData)
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		return OCRResult{}, errors.New("tesseract 失败: " + strings.TrimSpace(stderr.String()) + ": " + err.Error())
	}
	return parseTesseractTSV(stdout.String()), nil
}

// ocrScore 用「平均置信度 + 有效词数」粗评识别质量，用于 psm 选择。
func ocrScore(res OCRResult) float64 {
	if len(res.Words) == 0 {
		return 0
	}
	var sum float64
	for _, w := range res.Words {
		sum += w.Confidence
	}
	return sum/float64(len(res.Words)) + float64(len(res.Words))
}

// preprocessOCRImage 做最近邻 2x 放大（保留锐利笔画，不做插值模糊/灰度拉伸）。
// 返回处理后的图与放大倍数；bbox 需按 1/scale 缩回。
func preprocessOCRImage(img image.Image) (*image.RGBA, float64) {
	b := img.Bounds()
	w, h := b.Dx(), b.Dy()
	scale := float64(ocrUpscale)
	if float64(w)*scale > ocrMaxDimension || float64(h)*scale > ocrMaxDimension {
		scale = ocrMaxDimension / float64(maxInt(w, h))
	}
	if scale < 1 {
		scale = 1
	}
	nw, nh := maxInt(1, int(float64(w)*scale+0.5)), maxInt(1, int(float64(h)*scale+0.5))
	out := image.NewRGBA(image.Rect(0, 0, nw, nh))
	for y := 0; y < nh; y++ {
		sy := int(float64(y) / scale)
		if sy >= h {
			sy = h - 1
		}
		for x := 0; x < nw; x++ {
			sx := int(float64(x) / scale)
			if sx >= w {
				sx = w - 1
			}
			r, g, bl, a := img.At(b.Min.X+sx, b.Min.Y+sy).RGBA()
			off := (y*nw + x) * 4
			out.Pix[off], out.Pix[off+1], out.Pix[off+2], out.Pix[off+3] =
				uint8(r>>8), uint8(g>>8), uint8(bl>>8), uint8(a>>8)
		}
	}
	return out, scale
}

func scaleOCRResult(res *OCRResult, scale float64) {
	if scale <= 1 {
		return
	}
	div := func(v int) int { return int(float64(v) / scale + 0.5) }
	for i := range res.Words {
		sc := &res.Words[i].Box
		sc.X, sc.Y = div(sc.X), div(sc.Y)
		sc.Width, sc.Height = maxInt(1, div(sc.Width)), maxInt(1, div(sc.Height))
	}
	for i := range res.Lines {
		sc := &res.Lines[i].Box
		sc.X, sc.Y = div(sc.X), div(sc.Y)
		sc.Width, sc.Height = maxInt(1, div(sc.Width)), maxInt(1, div(sc.Height))
		for j := range res.Lines[i].Words {
			wc := &res.Lines[i].Words[j].Box
			wc.X, wc.Y = div(wc.X), div(wc.Y)
			wc.Width, wc.Height = maxInt(1, div(wc.Width)), maxInt(1, div(wc.Height))
		}
	}
}

func maxInt(a, b int) int {
	if a > b {
		return a
	}
	return b
}

func minInt(a, b int) int {
	if a < b {
		return a
	}
	return b
}

func parseTesseractTSV(tsv string) OCRResult {
	r := csv.NewReader(strings.NewReader(tsv))
	r.Comma = '\t'
	r.FieldsPerRecord = -1
	rows, err := r.ReadAll()
	if err != nil || len(rows) < 2 {
		return OCRResult{}
	}
	var res OCRResult
	lines := map[int]*OCRLine{}
	header := rows[0]
	col := func(name string) int {
		for i, h := range header {
			if h == name {
				return i
			}
		}
		return -1
	}
	ci := map[string]int{
		"level": col("level"), "line_num": col("line_num"), "block_num": col("block_num"),
		"left": col("left"), "top": col("top"), "width": col("width"), "height": col("height"),
		"conf": col("conf"), "text": col("text"),
	}
	for _, row := range rows[1:] {
		get := func(k string) string {
			i := ci[k]
			if i < 0 || i >= len(row) {
				return ""
			}
			return row[i]
		}
		if get("level") != "5" {
			continue
		}
		text := strings.TrimSpace(get("text"))
		if text == "" {
			continue
		}
		x, _ := strconv.Atoi(get("left"))
		y, _ := strconv.Atoi(get("top"))
		w, _ := strconv.Atoi(get("width"))
		h, _ := strconv.Atoi(get("height"))
		conf, _ := strconv.ParseFloat(get("conf"), 64)
		word := OCRWord{Text: text, Box: CaptureRect{X: x, Y: y, Width: w, Height: h}, Confidence: conf}
		res.Words = append(res.Words, word)
		key, _ := strconv.Atoi(get("line_num"))
		ln, ok := lines[key]
		if !ok {
			ln = &OCRLine{Box: word.Box}
			lines[key] = ln
		}
		if ln.Text == "" {
			ln.Text = text
		} else {
			ln.Text = joinOCRLineWords(ln.Text, text)
		}
		ln.Words = append(ln.Words, word)
		ln.Box = unionRect(ln.Box, word.Box)
	}
	// 按 block_num/line_num 顺序输出（map 顺序不确定，这里按行号升序）
	keys := make([]int, 0, len(lines))
	for k := range lines {
		keys = append(keys, k)
	}
	for i := 0; i < len(keys); i++ {
		for j := i + 1; j < len(keys); j++ {
			if keys[j] < keys[i] {
				keys[i], keys[j] = keys[j], keys[i]
			}
		}
	}
	for _, k := range keys {
		res.Lines = append(res.Lines, *lines[k])
	}
	return res
}

// joinOCRLineWords 拼接同一行的相邻词：中文单字之间不加空格，其余按空格分隔。
func joinOCRLineWords(prev, next string) string {
	if prev == "" {
		return next
	}
	if isCJKWord(prev) && isCJKWord(next) {
		return prev + next
	}
	return prev + " " + next
}

func isCJKWord(s string) bool {
	for _, r := range s {
		return r >= 0x4E00 && r <= 0x9FFF
	}
	return false
}

func unionRect(a, b CaptureRect) CaptureRect {
	x0 := min(a.X, b.X)
	y0 := min(a.Y, b.Y)
	x1 := max(a.X+a.Width, b.X+b.Width)
	y1 := max(a.Y+a.Height, b.Y+b.Height)
	return CaptureRect{X: x0, Y: y0, Width: x1 - x0, Height: y1 - y0}
}
