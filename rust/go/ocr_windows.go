package rustbackend

// Windows OCR：调用系统自带 Windows.Media.Ocr WinRT（无需分发模型）。

import (
	"bytes"
	"encoding/json"
	"errors"
	"image"
	"image/png"
	"os"
	"os/exec"
	"strings"
)

const winOcrPS = `
param([string]$ImagePath, [string]$Lang)
$ErrorActionPreference = 'Stop'
[Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime] | Out-Null
[Windows.Storage.Streams.IRandomAccessStream,Windows.Storage.Streams,ContentType=WindowsRuntime] | Out-Null
[Windows.Graphics.Imaging.BitmapDecoder,Windows.Graphics.Imaging,ContentType=WindowsRuntime] | Out-Null
[Windows.Graphics.Imaging.SoftwareBitmap,Windows.Graphics.Imaging,ContentType=WindowsRuntime] | Out-Null
[Windows.Media.Ocr.OcrEngine,Windows.Foundation,ContentType=WindowsRuntime] | Out-Null
[Windows.Globalization.Language,Windows.Globalization,ContentType=WindowsRuntime] | Out-Null

$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation` + "`" + `1'
})[0]
function Await($op, $resultType) {
    $asTask = $asTaskGeneric.MakeGenericMethod($resultType)
    $netTask = $asTask.Invoke($null, @($op))
    $netTask.Wait(-1) | Out-Null
    $netTask.Result
}

$file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($ImagePath)) ([Windows.Storage.StorageFile])
$stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
$decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
$bitmap = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])

$language = New-Object Windows.Globalization.Language($Lang)
$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($language)
if ($null -eq $engine) { $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages() }
if ($null -eq $engine) { throw 'no ocr language available' }
$result = Await ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult])

$lines = @()
foreach ($line in $result.Lines) {
    $words = @()
    foreach ($word in $line.Words) {
        $r = $word.BoundingRect
        $words += @{ text = $word.Text; box = @{ x = [int]$r.X; y = [int]$r.Y; width = [int]$r.Width; height = [int]$r.Height } }
    }
    $r = $line.BoundingRect
    $lines += @{ text = $line.Text; box = @{ x = [int]$r.X; y = [int]$r.Y; width = [int]$r.Width; height = [int]$r.Height }; words = $words }
}
@{ lines = $lines } | ConvertTo-Json -Depth 8 -Compress
`

func platformOCR(img image.Image, lang string) (OCRResult, error) {
	pngFile, err := os.CreateTemp("", "gxocr-*.png")
	if err != nil {
		return OCRResult{}, err
	}
	pngPath := pngFile.Name()
	defer os.Remove(pngPath)
	if err := png.Encode(pngFile, img); err != nil {
		pngFile.Close()
		return OCRResult{}, err
	}
	pngFile.Close()

	psFile, err := os.CreateTemp("", "gxocr-*.ps1")
	if err != nil {
		return OCRResult{}, err
	}
	psPath := psFile.Name()
	defer os.Remove(psPath)
	if _, err := psFile.WriteString(winOcrPS); err != nil {
		psFile.Close()
		return OCRResult{}, err
	}
	psFile.Close()

	cmd := exec.Command("powershell", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
		"-File", psPath, "-ImagePath", pngPath, "-Lang", winLang(lang))
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		return OCRResult{}, errors.New("Windows OCR 失败: " + strings.TrimSpace(stderr.String()) + ": " + err.Error())
	}
	var res OCRResult
	if err := json.Unmarshal(stdout.Bytes(), &res); err != nil {
		return OCRResult{}, err
	}
	return res, nil
}

// tesseract 的 eng/chi_sim 等映射到 Windows BCP-47 语言标签。
func winLang(lang string) string {
	switch strings.ToLower(lang) {
	case "chi_sim", "zh", "zh-cn", "zh-hans":
		return "zh-Hans-CN"
	case "chi_tra", "zh-tw", "zh-hant":
		return "zh-Hant-TW"
	case "jpn", "ja":
		return "ja-JP"
	case "kor", "ko":
		return "ko-KR"
	default:
		return "en-US"
	}
}
