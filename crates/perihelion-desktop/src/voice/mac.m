// The microphone, Apple Speech, playback and the system voice. Audio stays in
// memory: nothing here writes a file or opens a connection.
#import <AVFoundation/AVFoundation.h>
#import <AVFAudio/AVFAudio.h>
#import <CoreMedia/CoreMedia.h>
#import <Speech/Speech.h>

enum { PHGranted = 0, PHDenied = 1, PHUndescribed = 2 };

void perihelion_voice_free(void *ptr) { free(ptr); }

// Without its usage description macOS ends a process that asks.
static BOOL described(NSString *key) {
    return [[NSBundle mainBundle] objectForInfoDictionaryKey:key] != nil;
}

// Never on the main thread: it waits for the user's answer.
int perihelion_microphone_access(void) {
    AVAuthorizationStatus status = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
    if (status == AVAuthorizationStatusAuthorized) return PHGranted;
    if (status != AVAuthorizationStatusNotDetermined) return PHDenied;
    if (!described(@"NSMicrophoneUsageDescription")) return PHUndescribed;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block BOOL granted = NO;
    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL ok) {
        granted = ok;
        dispatch_semaphore_signal(done);
    }];
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    return granted ? PHGranted : PHDenied;
}

int perihelion_speech_access(void) {
    SFSpeechRecognizerAuthorizationStatus status = [SFSpeechRecognizer authorizationStatus];
    if (status == SFSpeechRecognizerAuthorizationStatusAuthorized) return PHGranted;
    if (status != SFSpeechRecognizerAuthorizationStatusNotDetermined) return PHDenied;
    if (!described(@"NSSpeechRecognitionUsageDescription")) return PHUndescribed;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block BOOL granted = NO;
    [SFSpeechRecognizer requestAuthorization:^(SFSpeechRecognizerAuthorizationStatus answer) {
        granted = answer == SFSpeechRecognizerAuthorizationStatusAuthorized;
        dispatch_semaphore_signal(done);
    }];
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    return granted ? PHGranted : PHDenied;
}

// One "id\tname" line for each connected microphone.
char *perihelion_microphones(void) {
    @autoreleasepool {
        NSMutableString *list = [NSMutableString string];
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        for (AVCaptureDevice *device in [AVCaptureDevice devicesWithMediaType:AVMediaTypeAudio]) {
#pragma clang diagnostic pop
            NSString *name = [[device.localizedName componentsSeparatedByCharactersInSet:
                [NSCharacterSet controlCharacterSet]] componentsJoinedByString:@" "];
            [list appendFormat:@"%@\t%@\n", device.uniqueID, name];
        }
        return strdup(list.UTF8String);
    }
}

@interface PHCapture : NSObject <AVCaptureAudioDataOutputSampleBufferDelegate>
@property(nonatomic, strong) AVCaptureSession *session;
@property(nonatomic, strong) AVCaptureAudioDataOutput *output;
@property(nonatomic, strong) NSMutableData *heard;
@property(nonatomic, strong) NSArray *observers;
// Set by a runtime error or an unplugged device, which may leave the session
// saying it still runs.
@property(atomic) BOOL failed;
@end

@implementation PHCapture
- (void)captureOutput:(AVCaptureOutput *)output
    didOutputSampleBuffer:(CMSampleBufferRef)sample
           fromConnection:(AVCaptureConnection *)connection {
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    if (!block) return;
    size_t length = CMBlockBufferGetDataLength(block);
    NSMutableData *chunk = [NSMutableData dataWithLength:length];
    if (CMBlockBufferCopyDataBytes(block, 0, length, chunk.mutableBytes) != noErr) return;
    @synchronized(self) {
        [self.heard appendData:chunk];
    }
}
@end

void *perihelion_capture_start(const char *uid, char **error) {
    @autoreleasepool {
        AVCaptureDevice *device = uid ? [AVCaptureDevice deviceWithUniqueID:@(uid)] : nil;
        if (!device) device = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeAudio];
        NSError *failure = nil;
        AVCaptureDeviceInput *input =
            device ? [AVCaptureDeviceInput deviceInputWithDevice:device error:&failure] : nil;
        if (!input) {
            *error = strdup(failure ? failure.localizedDescription.UTF8String : "No microphone is connected.");
            return NULL;
        }
        PHCapture *capture = [PHCapture new];
        capture.heard = [NSMutableData data];
        capture.session = [AVCaptureSession new];
        capture.output = [AVCaptureAudioDataOutput new];
        capture.output.audioSettings = @{
            AVFormatIDKey : @(kAudioFormatLinearPCM),
            AVSampleRateKey : @16000,
            AVNumberOfChannelsKey : @1,
            AVLinearPCMBitDepthKey : @16,
            AVLinearPCMIsFloatKey : @NO,
            AVLinearPCMIsBigEndianKey : @NO,
            AVLinearPCMIsNonInterleaved : @NO,
        };
        [capture.output setSampleBufferDelegate:capture
                                          queue:dispatch_queue_create("perihelion.microphone", NULL)];
        if (![capture.session canAddInput:input] || ![capture.session canAddOutput:capture.output]) {
            *error = strdup("Couldn't use that microphone.");
            return NULL;
        }
        [capture.session addInput:input];
        [capture.session addOutput:capture.output];
        __weak PHCapture *weak = capture;
        void (^ended)(NSNotification *) = ^(__unused NSNotification *note) { weak.failed = YES; };
        NSNotificationCenter *center = [NSNotificationCenter defaultCenter];
        capture.observers = @[
            [center addObserverForName:AVCaptureSessionRuntimeErrorNotification
                                object:capture.session
                                 queue:nil
                            usingBlock:ended],
            [center addObserverForName:AVCaptureDeviceWasDisconnectedNotification
                                object:device
                                 queue:nil
                            usingBlock:ended],
        ];
        [capture.session startRunning];
        if (!capture.session.running) {
            for (id observer in capture.observers) [center removeObserver:observer];
            *error = strdup("Couldn't start the microphone.");
            return NULL;
        }
        return (__bridge_retained void *)capture;
    }
}

// Moves up to `max` samples out. -1 once the device stopped on its own.
long perihelion_capture_read(void *handle, int16_t *into, size_t max) {
    PHCapture *capture = (__bridge PHCapture *)handle;
    @synchronized(capture) {
        size_t count = MIN(capture.heard.length / sizeof(int16_t), max);
        if (count == 0) return !capture.failed && capture.session.running ? 0 : -1;
        memcpy(into, capture.heard.bytes, count * sizeof(int16_t));
        [capture.heard replaceBytesInRange:NSMakeRange(0, count * sizeof(int16_t)) withBytes:NULL length:0];
        return (long)count;
    }
}

void perihelion_capture_stop(void *handle) {
    @autoreleasepool {
        PHCapture *capture = (__bridge_transfer PHCapture *)handle;
        for (id observer in capture.observers) [[NSNotificationCenter defaultCenter] removeObserver:observer];
        [capture.session stopRunning];
        [capture.output setSampleBufferDelegate:nil queue:NULL];
    }
}

// Blocking, so never on the main thread. NULL with `error` set on failure; both
// set when recognition stopped early and the text is only its start.
char *perihelion_recognize(const int16_t *samples, size_t count, const char *language,
                           const char *terms, char **error) {
    @autoreleasepool {
        NSLocale *locale = strlen(language) ? [NSLocale localeWithLocaleIdentifier:@(language)]
                                            : [NSLocale currentLocale];
        SFSpeechRecognizer *recognizer = [[SFSpeechRecognizer alloc] initWithLocale:locale];
        if (!recognizer || !recognizer.supportsOnDeviceRecognition) {
            *error = strdup("Apple Speech can’t transcribe this language on this Mac. Choose another language or destination in Settings → Voice.");
            return NULL;
        }
        if (!recognizer.available) {
            *error = strdup("Apple Speech isn’t available right now. Turn on Dictation in System Settings, then try again.");
            return NULL;
        }
        // One at a time: the handler below changes what it shares without a lock.
        NSOperationQueue *queue = [NSOperationQueue new];
        queue.maxConcurrentOperationCount = 1;
        recognizer.queue = queue;
        SFSpeechAudioBufferRecognitionRequest *request = [SFSpeechAudioBufferRecognitionRequest new];
        // The audio never leaves this Mac.
        request.requiresOnDeviceRecognition = YES;
        request.shouldReportPartialResults = YES;
        request.contextualStrings = [@(terms) componentsSeparatedByString:@"\n"];
        if (@available(macOS 13.0, *)) request.addsPunctuation = YES;
        AVAudioFormat *format = [[AVAudioFormat alloc] initWithCommonFormat:AVAudioPCMFormatInt16
                                                                 sampleRate:16000
                                                                   channels:1
                                                                interleaved:NO];
        AVAudioPCMBuffer *buffer =
            [[AVAudioPCMBuffer alloc] initWithPCMFormat:format
                                          frameCapacity:(AVAudioFrameCount)count];
        if (!buffer) {
            *error = strdup("Couldn’t prepare the recording.");
            return NULL;
        }
        memcpy(buffer.int16ChannelData[0], samples, count * sizeof(int16_t));
        buffer.frameLength = (AVAudioFrameCount)count;
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        // A long recording comes back one utterance at a time.
        NSMutableArray<NSString *> *said = [NSMutableArray array];
        __block NSString *latest = @"";
        __block NSError *failure = nil;
        SFSpeechRecognitionTask *task = [recognizer
            recognitionTaskWithRequest:request
                         resultHandler:^(SFSpeechRecognitionResult *result, NSError *problem) {
                             if (result) {
                                 latest = result.bestTranscription.formattedString;
                                 if (result.speechRecognitionMetadata) {
                                     [said addObject:latest];
                                     latest = @"";
                                 }
                             }
                             if (problem) failure = problem;
                             if (problem || result.final) dispatch_semaphore_signal(done);
                         }];
        [request appendAudioPCMBuffer:buffer];
        [request endAudio];
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 180 * NSEC_PER_SEC))) {
            [task cancel];
            *error = strdup("Apple Speech took too long to respond.");
            return NULL;
        }
        if (latest.length && ![latest isEqualToString:said.lastObject]) [said addObject:latest];
        // 1110 is "no speech detected".
        if (failure && said.count == 0 && failure.code != 1110) {
            *error = strdup(failure.localizedDescription.UTF8String);
            return NULL;
        }
        if (failure && failure.code != 1110) *error = strdup(failure.localizedDescription.UTF8String);
        return strdup([said componentsJoinedByString:@" "].UTF8String);
    }
}

void *perihelion_play_start(const uint8_t *bytes, size_t length) {
    @autoreleasepool {
        AVAudioPlayer *player =
            [[AVAudioPlayer alloc] initWithData:[NSData dataWithBytes:bytes length:length] error:NULL];
        // Before playing, so a speed can be set while it plays.
        player.enableRate = YES;
        if (![player play]) return NULL;
        return (__bridge_retained void *)player;
    }
}

int perihelion_play_playing(void *handle) {
    return ((__bridge AVAudioPlayer *)handle).playing;
}

void perihelion_play_pause(void *handle, int paused) {
    AVAudioPlayer *player = (__bridge AVAudioPlayer *)handle;
    if (paused)
        [player pause];
    else
        [player play];
}

double perihelion_play_seconds(void *handle) {
    return ((__bridge AVAudioPlayer *)handle).currentTime;
}

double perihelion_play_duration(void *handle) {
    return ((__bridge AVAudioPlayer *)handle).duration;
}

void perihelion_play_seek(void *handle, double seconds) {
    ((__bridge AVAudioPlayer *)handle).currentTime = seconds;
}

// 1 is normal speed; it takes 0.5 to 2.
void perihelion_play_rate(void *handle, float rate) {
    ((__bridge AVAudioPlayer *)handle).rate = rate;
}

void perihelion_play_stop(void *handle) {
    AVAudioPlayer *player = (__bridge_transfer AVAudioPlayer *)handle;
    [player stop];
}

@interface PHSpeaker : NSObject <AVSpeechSynthesizerDelegate>
@property(nonatomic, strong) AVSpeechSynthesizer *synthesizer;
@property(nonatomic) NSRange word;
@property(nonatomic) BOOL over;
@end

@implementation PHSpeaker
- (void)speechSynthesizer:(AVSpeechSynthesizer *)synthesizer
    willSpeakRangeOfSpeechString:(NSRange)range
                       utterance:(AVSpeechUtterance *)utterance {
    self.word = range;
}
- (void)speechSynthesizer:(AVSpeechSynthesizer *)synthesizer
    didFinishSpeechUtterance:(AVSpeechUtterance *)utterance {
    self.over = YES;
}
- (void)speechSynthesizer:(AVSpeechSynthesizer *)synthesizer
    didCancelSpeechUtterance:(AVSpeechUtterance *)utterance {
    self.over = YES;
}
@end

// Main thread, as are the two below. `speed` is 1 for normal.
void *perihelion_speak_start(const char *text, float speed, const char *language) {
    @autoreleasepool {
        NSString *words = [NSString stringWithUTF8String:text];
        if (!words) return NULL;
        PHSpeaker *speaker = [PHSpeaker new];
        speaker.synthesizer = [AVSpeechSynthesizer new];
        speaker.synthesizer.delegate = speaker;
        AVSpeechUtterance *utterance = [AVSpeechUtterance speechUtteranceWithString:words];
        // Apple's scale is steep above normal: its middle is normal speed.
        float factor = speed > 1 ? 1 + (speed - 1) / 3 : speed;
        utterance.rate = MIN(MAX(AVSpeechUtteranceDefaultSpeechRate * factor,
                                 AVSpeechUtteranceMinimumSpeechRate),
                             AVSpeechUtteranceMaximumSpeechRate);
        if (strlen(language)) utterance.voice = [AVSpeechSynthesisVoice voiceWithLanguage:@(language)];
        [speaker.synthesizer speakUtterance:utterance];
        return (__bridge_retained void *)speaker;
    }
}

// 0 once it finished; else where the word being read is, in UTF-16 units.
int perihelion_speak_word(void *handle, size_t *start, size_t *length) {
    PHSpeaker *speaker = (__bridge PHSpeaker *)handle;
    *start = speaker.word.location;
    *length = speaker.word.length;
    return !speaker.over;
}

void perihelion_speak_pause(void *handle, int paused) {
    PHSpeaker *speaker = (__bridge PHSpeaker *)handle;
    if (paused)
        [speaker.synthesizer pauseSpeakingAtBoundary:AVSpeechBoundaryImmediate];
    else
        [speaker.synthesizer continueSpeaking];
}

void perihelion_speak_stop(void *handle) {
    PHSpeaker *speaker = (__bridge_transfer PHSpeaker *)handle;
    speaker.synthesizer.delegate = nil;
    [speaker.synthesizer stopSpeakingAtBoundary:AVSpeechBoundaryImmediate];
}
