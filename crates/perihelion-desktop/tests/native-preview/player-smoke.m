// Run from repository root with: scripts/test-native-preview.sh
// Offscreen, silent, app-owned NSWindow; does not read the desktop or user files.
#import <AppKit/AppKit.h>
#import <AVKit/AVKit.h>
#import <AVFoundation/AVFoundation.h>
#import <math.h>
#include <stdio.h>
int perihelion_media_sheet(void *parent, const char *path);
static AVPlayerView *findPlayer(NSView *view) {
    if ([view isKindOfClass:[AVPlayerView class]]) return (AVPlayerView *)view;
    for (NSView *child in view.subviews) {
        AVPlayerView *v = findPlayer(child);
        if (v) return v;
    }
    return nil;
}
static void tick(void) {
    [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.04]];
}
int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc != 2) return 1;
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
        NSWindow *w = [[NSWindow alloc] initWithContentRect:NSMakeRect(-8000,-8000,640,480)
            styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
        if (!perihelion_media_sheet((__bridge void *)w.contentView, argv[1])) return 2;
        NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:7];
        AVPlayerView *view = nil;
        BOOL advanced = NO;
        while (deadline.timeIntervalSinceNow > 0) {
            tick();
            view = findPlayer(w.attachedSheet.contentView);
            if (!view || !view.player) continue;
            const double pos = CMTimeGetSeconds(view.player.currentTime);
            if (isfinite(pos) && pos > .05) { advanced = YES; break; }
        }
        if (!advanced) { fprintf(stderr,"Native playback did not advance\n"); return 3; }
        [view.player pause];
        [view.player seekToTime:kCMTimeZero toleranceBefore:kCMTimeZero toleranceAfter:kCMTimeZero];
        NSDate *seekDeadline = [NSDate dateWithTimeIntervalSinceNow:2];
        while (seekDeadline.timeIntervalSinceNow > 0 && CMTimeGetSeconds(view.player.currentTime) > .04) tick();
        if (view.player.rate != 0 || CMTimeGetSeconds(view.player.currentTime) > .04) return 4;
        [NSApp endSheet:w.attachedSheet returnCode:NSAlertFirstButtonReturn];
        NSDate *closeDeadline = [NSDate dateWithTimeIntervalSinceNow:2];
        while (closeDeadline.timeIntervalSinceNow > 0 && (view.player || w.attachedSheet)) tick();
        if (view.player || w.attachedSheet) return 5;
        puts("PASS: Perihelion sheet played a silent video; pause, seek and close succeeded.");
    }
    return 0;
}
