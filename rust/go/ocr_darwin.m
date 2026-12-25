// macOS Vision framework OCR 桥（由 ocr_darwin.go 经 cgo 编译）。
#import <Vision/Vision.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#include <stdlib.h>
#include <string.h>

char* gx_vision_ocr(const uint8_t* rgba, int w, int h, const char* lang) {
    if (!rgba || w <= 0 || h <= 0) return NULL;
    @autoreleasepool {
        CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
        CGContextRef ctx = CGBitmapContextCreate((void*)rgba, (size_t)w, (size_t)h, 8, (size_t)w * 4,
                                                  cs, kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
        CGColorSpaceRelease(cs);
        if (!ctx) return NULL;
        CGImageRef cg = CGBitmapContextCreateImage(ctx);
        CGContextRelease(ctx);
        if (!cg) return NULL;

        VNImageRequestHandler* handler = [[VNImageRequestHandler alloc] initWithCGImage:cg options:@{}];
        VNRecognizeTextRequest* req = [[VNRecognizeTextRequest alloc] init];
        req.recognitionLevel = VNRequestTextRecognitionLevelAccurate;
        req.usesLanguageCorrection = YES;
        NSString* language = [NSString stringWithUTF8String:(lang ? lang : "en-US")];
        if (language.length > 0) {
            req.recognitionLanguages = @[language];
        }
        NSError* err = nil;
        BOOL ok = [handler performRequests:@[req] error:&err];
        CGImageRelease(cg);
        if (!ok) return NULL;

        NSMutableArray* outLines = [NSMutableArray array];
        for (VNRecognizedTextObservation* obs in req.results) {
            VNRecognizedText* cand = [[obs topCandidates:1] firstObject];
            if (!cand) continue;
            CGRect b = obs.boundingBox;
            int x = (int)(b.origin.x * w);
            int y = (int)((1.0 - b.origin.y - b.size.height) * h);
            int bw = (int)(b.size.width * w);
            int bh = (int)(b.size.height * h);
            NSDictionary* box = @{@"x": @(x), @"y": @(y), @"width": @(bw), @"height": @(bh)};
            NSDictionary* word = @{@"text": cand.string, @"box": box, @"confidence": @(cand.confidence)};
            [outLines addObject:@{@"text": cand.string, @"box": box, @"words": @[word]}];
        }
        NSData* data = [NSJSONSerialization dataWithJSONObject:@{@"lines": outLines} options:0 error:nil];
        if (!data) return NULL;
        char* out = (char*)malloc(data.length + 1);
        if (!out) return NULL;
        memcpy(out, data.bytes, data.length);
        out[data.length] = '\0';
        return out;
    }
}

void gx_vision_ocr_free(char* s) { free(s); }
