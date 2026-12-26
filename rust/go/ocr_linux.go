package rustbackend

// Linux OCR：调用本地 tesseract（TSV 输出含单词级 bbox 与置信度）。

import (
	"bytes"
	"encoding/csv"
	"errors"
	"image"
	"image/png"
	"os"
	"os/exec"
	"strconv"
	"strings"
)

func platformOCR(img image.Image, lang string) (OCRResult, error) {
	bin, err := exec.LookPath("tesseract")
	if err != nil {
		return OCRResult{}, errors.New("未安装 tesseract，无法进行本地 OCR")
	}
	f, err := os.CreateTemp("", "gxocr-*.png")
	if err != nil {
		return OCRResult{}, err
	}
	path := f.Name()
	defer os.Remove(path)
	if err := png.Encode(f, img); err != nil {
		f.Close()
		return OCRResult{}, err
	}
	if err := f.Close(); err != nil {
		return OCRResult{}, err
	}
	cmd := exec.Command(bin, path, "stdout", "-l", lang, "--psm", "6", "tsv")
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		return OCRResult{}, errors.New("tesseract 失败: " + strings.TrimSpace(stderr.String()) + ": " + err.Error())
	}
	return parseTesseractTSV(stdout.String()), nil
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
