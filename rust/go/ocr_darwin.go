package rustbackend

// macOS OCR：系统 Vision framework（VNRecognizeTextRequest），零外部模型依赖。
// 需 macOS 10.15+。

/*
#cgo darwin CFLAGS: -x objective-c -fobjc-arc
#cgo darwin LDFLAGS: -framework Vision -framework CoreGraphics -framework Foundation
#include <stdint.h>
#include <stdlib.h>
char* gx_vision_ocr(const uint8_t* rgba, int w, int h, const char* lang);
void gx_vision_ocr_free(char* s);
*/
import "C"

import (
	"encoding/json"
	"errors"
	"image"
	"unsafe"
)

func platformOCR(img image.Image, lang string) (OCRResult, error) {
	rgba := toRGBA(img)
	p := tightPixels(rgba)
	defer releaseTight(p, rgba)
	b := img.Bounds()
	if b.Empty() {
		return OCRResult{}, nil
	}
	cl := C.CString(lang)
	defer C.free(unsafe.Pointer(cl))
	ptr := C.gx_vision_ocr((*C.uint8_t)(unsafe.Pointer(&p[0])), C.int(b.Dx()), C.int(b.Dy()), cl)
	if ptr == nil {
		return OCRResult{}, errors.New("Vision OCR 失败（需 macOS 10.15+）")
	}
	defer C.gx_vision_ocr_free(ptr)
	var res OCRResult
	if err := json.Unmarshal([]byte(C.GoString(ptr)), &res); err != nil {
		return OCRResult{}, err
	}
	return res, nil
}
