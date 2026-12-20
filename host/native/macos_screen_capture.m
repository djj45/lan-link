#import <Foundation/Foundation.h>
#import <AppKit/AppKit.h>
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

uint64_t lan_macos_pasteboard_change_count(void) {
    @autoreleasepool {
        NSInteger count = [[NSPasteboard generalPasteboard] changeCount];
        return count > 0 ? (uint64_t)count : 0;
    }
}

static SCStreamConfiguration *streamConfiguration(LanScreenSettings settings) {
    SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];
    config.width = settings.width;
    config.height = settings.height;
    // Leave ~1.5 ms headroom before a 16.67 ms 60 Hz VSync so ScreenCaptureKit
    // never drops every second VSync on minor display clock jitter, while still
    // pacing 120 Hz ProMotion displays around ~60-66 Hz.
    int32_t targetFps = settings.fps >= 60 ? 66 : (int32_t)(settings.fps > 0 ? settings.fps : 30);
    config.minimumFrameInterval = CMTimeMake(1, targetFps);
    config.pixelFormat = kCVPixelFormatType_32BGRA;
    config.showsCursor = settings.shows_cursor != 0;
    config.scalesToFit = YES;
    config.queueDepth = 5;
    return config;
}

static BOOL sameStreamConfig(LanScreenSettings a, LanScreenSettings b) {
    return a.width == b.width && a.height == b.height
        && a.fps == b.fps && a.shows_cursor == b.shows_cursor;
}

static BOOL sameSettings(LanScreenSettings a, LanScreenSettings b) {
    return sameStreamConfig(a, b)
        && a.quality == b.quality && a.motion_quality == b.motion_quality
        && a.regions == b.regions;
}

static BOOL sampleBufferAllowsCapture(CMSampleBufferRef sampleBuffer, BOOL hasReferenceForSize) {
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (!attachments || CFArrayGetCount(attachments) == 0) {
        return YES;
    }
    NSDictionary *info = (__bridge NSDictionary *)CFArrayGetValueAtIndex(attachments, 0);
    if (![info isKindOfClass:[NSDictionary class]]) {
        return YES;
    }
    NSNumber *status = info[SCStreamFrameInfoStatus];
    if (status && status.integerValue != SCFrameStatusComplete) {
        return NO;
    }
    // The initial frame of a newly started or resized stream can report a single
    // zero-sized dirty rect; always let it through to establish a reference.
    if (!hasReferenceForSize) {
        return YES;
    }
    NSArray *dirtyRects = info[SCStreamFrameInfoDirtyRects];
    if (![dirtyRects isKindOfClass:[NSArray class]]) {
        return YES;
    }
    for (id item in dirtyRects) {
        CGRect rect = CGRectZero;
        if (CFGetTypeID((__bridge CFTypeRef)item) == CFDictionaryGetTypeID()) {
            if (CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)item, &rect)
                && !CGRectIsEmpty(rect)) {
                return YES;
            }
        } else if ([item isKindOfClass:[NSValue class]]) {
            rect = [(NSValue *)item rectValue];
            if (!CGRectIsEmpty(rect)) {
                return YES;
            }
        }
    }
    return NO;
}

static NSData *encodeLockedRegionPng(
    const uint8_t *baseAddr,
    size_t bytesPerRow,
    size_t width,
    size_t height,
    CGColorSpaceRef colorSpace,
    CGRect cropRect
) {
    CGDataProviderRef provider = CGDataProviderCreateWithData(
        NULL,
        baseAddr,
        height * bytesPerRow,
        NULL
    );
    if (!provider) {
        return nil;
    }
    CGImageRef fullImage = CGImageCreate(
        width,
        height,
        8,
        32,
        bytesPerRow,
        colorSpace,
        kCGBitmapByteOrder32Little | kCGImageAlphaNoneSkipFirst,
        provider,
        NULL,
        false,
        kCGRenderingIntentDefault
    );
    CGDataProviderRelease(provider);
    if (!fullImage) {
        return nil;
    }
    CGImageRef cropped = CGImageCreateWithImageInRect(fullImage, cropRect);
    CGImageRelease(fullImage);
    if (!cropped) {
        return nil;
    }
    NSMutableData *pngData = [NSMutableData dataWithCapacity:16 * 1024];
    CGImageDestinationRef dest = CGImageDestinationCreateWithData(
        (__bridge CFMutableDataRef)pngData,
        CFSTR("public.png"),
        1,
        NULL
    );
    BOOL ok = NO;
    if (dest) {
        CGImageDestinationAddImage(dest, cropped, NULL);
        ok = CGImageDestinationFinalize(dest);
        CFRelease(dest);
    }
    CGImageRelease(cropped);
    return (ok && pngData.length > 0) ? pngData : nil;
}

@interface LanScreenStreamCapture : NSObject <SCStreamOutput, SCStreamDelegate>
@property (nonatomic, strong, nullable) SCStream *stream;
@property (nonatomic, strong) dispatch_queue_t sampleQueue;
@property (nonatomic, strong) CIContext *ciContext;
@property (nonatomic, assign) CGColorSpaceRef colorSpace;
@property (nonatomic, assign) const void *userData;
@property (nonatomic, assign) LanScreenSettingsCallback settings;
@property (nonatomic, assign) LanScreenPlanCallback planFrame;
@property (nonatomic, assign) LanScreenFrameCallback callback;
@property (nonatomic, assign) LanScreenSettings activeSettings;
@property (nonatomic, assign) uint32_t sourceWidth;
@property (nonatomic, assign) uint32_t sourceHeight;
@property (nonatomic, assign) size_t lastEncodedWidth;
@property (nonatomic, assign) size_t lastEncodedHeight;
@property (nonatomic, assign, nullable) CVImageBufferRef pendingSettleBuffer;
@property (nonatomic, assign) uint64_t settleGeneration;
@property (nonatomic, assign) BOOL settleTimerArmed;
@property (nonatomic, assign) BOOL configuring;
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

- (void)clearPendingSettleBuffer {
    if (_pendingSettleBuffer) {
        CVBufferRelease(_pendingSettleBuffer);
        _pendingSettleBuffer = NULL;
    }
    _settleTimerArmed = NO;
    _settleGeneration++;
}

- (void)scheduleSettleForBuffer:(CVImageBufferRef)pixelBuffer resetDeadline:(BOOL)resetDeadline {
    CVBufferRetain(pixelBuffer);
    if (_pendingSettleBuffer) {
        CVBufferRelease(_pendingSettleBuffer);
    }
    _pendingSettleBuffer = pixelBuffer;
    if (resetDeadline || !self.settleTimerArmed) {
        self.settleTimerArmed = YES;
        uint64_t gen = ++self.settleGeneration;
        __weak typeof(self) weakSelf = self;
        dispatch_after(
            dispatch_time(DISPATCH_TIME_NOW, (int64_t)(185 * NSEC_PER_MSEC)),
            self.sampleQueue,
            ^{
                __strong typeof(weakSelf) strongSelf = weakSelf;
                if (!strongSelf || strongSelf.stopped
                    || strongSelf.settleGeneration != gen) {
                    return;
                }
                strongSelf.settleTimerArmed = NO;
                CVImageBufferRef settleBuf = strongSelf.pendingSettleBuffer;
                if (!settleBuf) {
                    return;
                }
                strongSelf.pendingSettleBuffer = NULL;
                @autoreleasepool {
                    [strongSelf encodePixelBuffer:settleBuf settlePass:YES];
                }
                CVBufferRelease(settleBuf);
            }
        );
    }
}

- (void)dealloc {
    [self clearPendingSettleBuffer];
    if (_colorSpace) {
        CGColorSpaceRelease(_colorSpace);
        _colorSpace = NULL;
    }
}

// All stream state and Rust callbacks live on sampleQueue. Read the newest
// request after each asynchronous operation, coalescing resizes even when the
// first subscribe is still waiting for the display list.
- (void)applyLatestSettings {
    if (self.stopped || !self.stream || self.configuring || !self.settings) {
        return;
    }
    LanScreenSettings next = self.settings(self.userData, self.sourceWidth, self.sourceHeight);
    if (!next.width || !next.height || sameSettings(self.activeSettings, next)) {
        return;
    }
    if (sameStreamConfig(self.activeSettings, next)) {
        self.activeSettings = next;
        return;
    }
    self.configuring = YES;
    [self.stream updateConfiguration:streamConfiguration(next) completionHandler:^(NSError *error) {
        dispatch_async(self.sampleQueue, ^{
            if (self.stopped || !self.settings) {
                return;
            }
            self.configuring = NO;
            if (!error) {
                self.activeSettings = next;
            } else {
                // Keep the working stream on failure. Don't loop on a
                // rejected size, but don't lose a newer request either.
                LanScreenSettings latest = self.settings(self.userData, self.sourceWidth, self.sourceHeight);
                if (sameSettings(latest, next)) {
                    return;
                }
            }
            [self applyLatestSettings];
        });
    }];
}

- (void)startDisplay:(SCDisplay *)display {
    self.logicalFrame = display.frame;
    // Keep input in display points even when encoding a smaller Retina frame.
    uint32_t width = (uint32_t)display.width;
    uint32_t height = (uint32_t)display.height;
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display.displayID);
    if (mode) {
        size_t pixelW = CGDisplayModeGetPixelWidth(mode);
        size_t pixelH = CGDisplayModeGetPixelHeight(mode);
        if (pixelW >= width && pixelH >= height) {
            width = (uint32_t)pixelW;
            height = (uint32_t)pixelH;
        }
        CGDisplayModeRelease(mode);
    }
    self.sourceWidth = width;
    self.sourceHeight = height;
    if (!self.settings) {
        self.stopped = YES;
        return;
    }
    LanScreenSettings initial = self.settings(self.userData, width, height);
    if (!initial.width || !initial.height) {
        self.stopped = YES;
        return;
    }
    self.activeSettings = initial;
    SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
    SCStream *stream = [[SCStream alloc] initWithFilter:filter
                                        configuration:streamConfiguration(initial)
                                             delegate:self];
    NSError *error = nil;
    BOOL ok = [stream addStreamOutput:self
                                 type:SCStreamOutputTypeScreen
                   sampleHandlerQueue:self.sampleQueue
                                error:&error];
    if (!ok || error || self.stopped) {
        self.stopped = YES;
        return;
    }
    // Publish the stream only after startup. If the last viewer leaves
    // during startup, stop it once running without touching the Rust context.
    [stream startCaptureWithCompletionHandler:^(NSError *startError) {
        dispatch_async(self.sampleQueue, ^{
            if (startError) {
                self.stopped = YES;
                return;
            }
            if (self.stopped) {
                [stream stopCaptureWithCompletionHandler:nil];
                return;
            }
            self.stream = stream;
            [self applyLatestSettings];
        });
    }];
}

- (void)encodePixelBuffer:(CVImageBufferRef)pixelBuffer settlePass:(BOOL)settlePass {
    if (self.stopped || !pixelBuffer || !self.planFrame || !self.callback) {
        return;
    }
    size_t width = CVPixelBufferGetWidth(pixelBuffer);
    size_t height = CVPixelBufferGetHeight(pixelBuffer);
    if (width == 0 || height == 0 || width > 65535 || height > 65535) {
        return;
    }

    if (CVPixelBufferLockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return;
    }
    const uint8_t *baseAddr = (const uint8_t *)CVPixelBufferGetBaseAddress(pixelBuffer);
    size_t bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer);
    if (!baseAddr) {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
        return;
    }

    LanScreenFramePlan plan = self.planFrame(
        self.userData,
        baseAddr,
        bytesPerRow,
        (uint16_t)width,
        (uint16_t)height,
        self.activeSettings,
        settlePass ? 1 : 0
    );
    if (plan.kind == LAN_SC_FRAME_SKIP) {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
        return;
    }
    if (plan.kind == LAN_SC_FRAME_DEFER_SETTLE) {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
        [self scheduleSettleForBuffer:pixelBuffer resetDeadline:NO];
        return;
    }

    NSData *regionPng = nil;
    if (plan.kind == LAN_SC_FRAME_JPEG_WITH_REGION_PNG && plan.region_w > 0 && plan.region_h > 0) {
        CGRect crop = CGRectMake(plan.region_x, plan.region_y, plan.region_w, plan.region_h);
        regionPng = encodeLockedRegionPng(baseAddr, bytesPerRow, width, height, self.colorSpace, crop);
    }
    CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);

    if (plan.is_clean_base) {
        [self clearPendingSettleBuffer];
    } else {
        [self scheduleSettleForBuffer:pixelBuffer resetDeadline:(plan.arm_settle != 0)];
    }

    CIImage *ciImage = [CIImage imageWithCVImageBuffer:pixelBuffer];
    if (!ciImage) {
        return;
    }
    NSDictionary *options = @{
        (__bridge NSString *)kCGImageDestinationLossyCompressionQuality: @(plan.jpeg_quality)
    };
    NSData *jpegData = [self.ciContext JPEGRepresentationOfImage:ciImage
                                                      colorSpace:self.colorSpace
                                                         options:options];
    if (!jpegData || jpegData.length == 0 || self.stopped || !self.callback) {
        return;
    }

    self.lastEncodedWidth = width;
    self.lastEncodedHeight = height;

    LanScreenFrameMeta meta;
    memset(&meta, 0, sizeof(meta));
    meta.display_index = self.displayIndex;
    meta.display_count = self.displayCount;
    meta.is_clean_base = plan.is_clean_base;
    meta.pixel_width = (uint16_t)width;
    meta.pixel_height = (uint16_t)height;
    if (regionPng && regionPng.length > 0) {
        meta.region_x = plan.region_x;
        meta.region_y = plan.region_y;
        meta.region_w = plan.region_w;
        meta.region_h = plan.region_h;
        meta.region_base_seq = plan.region_base_seq;
    }
    meta.logical_x = self.logicalFrame.origin.x;
    meta.logical_y = self.logicalFrame.origin.y;
    meta.logical_width = self.logicalFrame.size.width;
    meta.logical_height = self.logicalFrame.size.height;

    self.callback(
        self.userData,
        (const uint8_t *)jpegData.bytes,
        (size_t)jpegData.length,
        regionPng ? (const uint8_t *)regionPng.bytes : NULL,
        regionPng ? (size_t)regionPng.length : 0,
        meta
    );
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
    size_t width = CVPixelBufferGetWidth(pixelBuffer);
    size_t height = CVPixelBufferGetHeight(pixelBuffer);
    BOOL hasReferenceForSize = (width > 0 && width == self.lastEncodedWidth && height == self.lastEncodedHeight);
    if (!sampleBufferAllowsCapture(sampleBuffer, hasReferenceForSize)) {
        return;
    }
    @autoreleasepool {
        [self encodePixelBuffer:pixelBuffer settlePass:NO];
    }
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    self.stopped = YES;
}

@end

void *lan_sc_stream_start(
    uint32_t display_index,
    const void *user_data,
    LanScreenSettingsCallback settings,
    LanScreenPlanCallback plan_frame,
    LanScreenFrameCallback callback
) {
    LanScreenStreamCapture *capturer = [[LanScreenStreamCapture alloc] init];
    capturer.userData = user_data;
    capturer.settings = settings;
    capturer.planFrame = plan_frame;
    capturer.callback = callback;

    [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                               onScreenWindowsOnly:YES
                                                 completionHandler:^(SCShareableContent * _Nullable content, NSError * _Nullable error) {
        dispatch_async(capturer.sampleQueue, ^{
            if (error || !content || content.displays.count == 0 || capturer.stopped) {
                capturer.stopped = YES;
                return;
            }
            NSUInteger total = content.displays.count;
            NSUInteger idx = (display_index < total) ? display_index : 0;
            capturer.displayIndex = (uint8_t)idx;
            capturer.displayCount = (uint8_t)(total > 255 ? 255 : total);
            [capturer startDisplay:content.displays[idx]];
        });
    }];

    return (__bridge_retained void *)capturer;
}

uint8_t lan_sc_stream_update(void *handle) {
    LanScreenStreamCapture *capturer = (__bridge LanScreenStreamCapture *)handle;
    if (!capturer || capturer.stopped) {
        return 0;
    }
    dispatch_async(capturer.sampleQueue, ^{
        [capturer applyLatestSettings];
    });
    return 1;
}

void lan_sc_stream_stop(void *handle) {
    if (!handle) {
        return;
    }
    LanScreenStreamCapture *capturer = (__bridge_transfer LanScreenStreamCapture *)handle;
    capturer.stopped = YES;
    // Drain callbacks unconditionally, including during asynchronous startup.
    // Rust drops its context immediately after this function returns.
    dispatch_sync(capturer.sampleQueue, ^{
        [capturer clearPendingSettleBuffer];
        capturer.callback = NULL;
        capturer.planFrame = NULL;
        capturer.settings = NULL;
        capturer.userData = NULL;
        SCStream *stream = capturer.stream;
        capturer.stream = nil;
        [stream stopCaptureWithCompletionHandler:nil];
    });
}
