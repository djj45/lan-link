#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <CoreImage/CoreImage.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ImageIO/ImageIO.h>
#include "macos_screen_capture.h"

uint8_t lan_sc_preflight_permission(void) {
    return CGPreflightScreenCaptureAccess() ? 1 : 0;
}

uint8_t lan_sc_request_permission(void) {
    return CGRequestScreenCaptureAccess() ? 1 : 0;
}

@interface LanScreenStreamCapture : NSObject <SCStreamOutput, SCStreamDelegate>
@property (nonatomic, strong, nullable) SCStream *stream;
@property (nonatomic, strong) dispatch_queue_t sampleQueue;
@property (nonatomic, strong) CIContext *ciContext;
@property (nonatomic, assign) CGColorSpaceRef colorSpace;
@property (nonatomic, assign) void *userData;
@property (nonatomic, assign) LanScreenFrameCallback callback;
@property (nonatomic, assign) float jpegQuality;
@property (nonatomic, assign) uint8_t displayIndex;
@property (nonatomic, assign) uint8_t displayCount;
@property (nonatomic, assign) CGRect logicalFrame;
@property (atomic, assign) BOOL stopped;
@end

@implementation LanScreenStreamCapture

- (instancetype)init {
    self = [super init];
    if (self) {
        _sampleQueue = dispatch_queue_create("com.lancontrol.scstream", DISPATCH_QUEUE_SERIAL);
        _ciContext = [CIContext contextWithOptions:@{
            kCIContextUseSoftwareRenderer: @NO,
            kCIContextCacheIntermediates: @NO
        }];
        _colorSpace = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        if (!_colorSpace) {
            _colorSpace = CGColorSpaceCreateDeviceRGB();
        }
        _stopped = NO;
    }
    return self;
}

- (void)dealloc {
    if (_colorSpace) {
        CGColorSpaceRelease(_colorSpace);
        _colorSpace = NULL;
    }
}

- (void)stream:(SCStream *)stream
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
        ofType:(SCStreamOutputType)type {
    if (self.stopped || type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sampleBuffer)) {
        return;
    }
    CVImageBufferRef pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pixelBuffer) {
        return;
    }

    @autoreleasepool {
        size_t width = CVPixelBufferGetWidth(pixelBuffer);
        size_t height = CVPixelBufferGetHeight(pixelBuffer);
        if (width == 0 || height == 0) {
            return;
        }

        CIImage *ciImage = [CIImage imageWithCVImageBuffer:pixelBuffer];
        if (!ciImage) {
            return;
        }

        NSDictionary *options = @{
            (__bridge NSString *)kCGImageDestinationLossyCompressionQuality: @(self.jpegQuality)
        };
        NSData *jpegData = [self.ciContext JPEGRepresentationOfImage:ciImage
                                                          colorSpace:self.colorSpace
                                                             options:options];
        if (!jpegData || jpegData.length == 0 || self.stopped) {
            return;
        }

        LanScreenFrameMeta meta;
        meta.display_index = self.displayIndex;
        meta.display_count = self.displayCount;
        meta.pixel_width = (uint16_t)(width > 65535 ? 65535 : width);
        meta.pixel_height = (uint16_t)(height > 65535 ? 65535 : height);
        meta.logical_x = self.logicalFrame.origin.x;
        meta.logical_y = self.logicalFrame.origin.y;
        meta.logical_width = self.logicalFrame.size.width;
        meta.logical_height = self.logicalFrame.size.height;

        if (self.callback && !self.stopped) {
            self.callback(
                self.userData,
                (const uint8_t *)jpegData.bytes,
                (size_t)jpegData.length,
                meta
            );
        }
    }
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    self.stopped = YES;
}

@end

void *lan_sc_stream_start(
    uint32_t display_index,
    uint32_t max_width,
    uint32_t target_fps,
    float jpeg_quality,
    void *user_data,
    LanScreenFrameCallback callback
) {
    LanScreenStreamCapture *capturer = [[LanScreenStreamCapture alloc] init];
    capturer.userData = user_data;
    capturer.callback = callback;
    capturer.jpegQuality = (jpeg_quality < 0.2f) ? 0.2f : ((jpeg_quality > 0.96f) ? 0.96f : jpeg_quality);

    uint32_t clampedFps = (target_fps < 1) ? 1 : ((target_fps > 60) ? 60 : target_fps);
    // max_width == 0 denotes full 1:1 native Retina physical resolution (capped safely at 4096px)
    uint32_t clampedMaxW = (max_width == 0)
        ? 4096
        : ((max_width < 480) ? 480 : ((max_width > 4096) ? 4096 : max_width));

    [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                               onScreenWindowsOnly:YES
                                                 completionHandler:^(SCShareableContent * _Nullable content, NSError * _Nullable error) {
        if (error || !content || content.displays.count == 0 || capturer.stopped) {
            return;
        }

        NSUInteger total = content.displays.count;
        NSUInteger idx = (display_index < total) ? display_index : 0;
        SCDisplay *display = content.displays[idx];

        capturer.displayIndex = (uint8_t)idx;
        capturer.displayCount = (uint8_t)(total > 255 ? 255 : total);
        capturer.logicalFrame = display.frame;

        // Query true physical Retina pixel dimensions (e.g. 3024x1964 instead of 1512x982 logical points)
        double srcW = (double)display.width;
        double srcH = (double)display.height;
        CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display.displayID);
        if (mode) {
            size_t pixelW = CGDisplayModeGetPixelWidth(mode);
            size_t pixelH = CGDisplayModeGetPixelHeight(mode);
            if (pixelW >= (size_t)display.width && pixelH >= (size_t)display.height) {
                srcW = (double)pixelW;
                srcH = (double)pixelH;
            }
            CGDisplayModeRelease(mode);
        }
        if (srcW < 1.0) srcW = 1920.0;
        if (srcH < 1.0) srcH = 1080.0;

        double scale = ((double)clampedMaxW < srcW) ? ((double)clampedMaxW / srcW) : 1.0;
        // ScreenCaptureKit requires even pixel dimensions
        NSUInteger outW = ((NSUInteger)(srcW * scale) / 2) * 2;
        NSUInteger outH = ((NSUInteger)(srcH * scale) / 2) * 2;
        if (outW < 320) outW = 320;
        if (outH < 200) outH = 200;

        SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
        SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];
        config.width = outW;
        config.height = outH;
        config.minimumFrameInterval = CMTimeMake(1, (int32_t)clampedFps);
        config.pixelFormat = kCVPixelFormatType_32BGRA;
        config.showsCursor = YES;
        config.scalesToFit = YES;
        config.queueDepth = 3;

        NSError *addErr = nil;
        SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:config delegate:capturer];
        BOOL ok = [stream addStreamOutput:capturer
                                     type:SCStreamOutputTypeScreen
                       sampleHandlerQueue:capturer.sampleQueue
                                    error:&addErr];
        if (!ok || addErr || capturer.stopped) {
            return;
        }

        capturer.stream = stream;
        [stream startCaptureWithCompletionHandler:^(NSError * _Nullable startError) {
            if (startError) {
                capturer.stopped = YES;
            }
        }];
    }];

    return (__bridge_retained void *)capturer;
}

void lan_sc_stream_stop(void *handle) {
    if (!handle) {
        return;
    }
    LanScreenStreamCapture *capturer = (__bridge_transfer LanScreenStreamCapture *)handle;
    capturer.stopped = YES;
    capturer.callback = NULL;
    SCStream *stream = capturer.stream;
    capturer.stream = nil;
    if (stream) {
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        [stream stopCaptureWithCompletionHandler:^(NSError * _Nullable error) {
            dispatch_semaphore_signal(sem);
        }];
        // Wait briefly (up to 400ms) so in-flight sampleQueue callbacks drain before user_data frees
        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(400 * NSEC_PER_MSEC)));
        dispatch_sync(capturer.sampleQueue, ^{});
    }
}
