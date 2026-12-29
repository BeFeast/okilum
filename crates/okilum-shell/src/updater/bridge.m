// Sparkle owns selection, validation and installation. Okilum owns all update
// presentation through Rust About; neither updater creates standard windows.
#import <AppKit/AppKit.h>
#import <Security/Security.h>
#import <Sparkle/Sparkle.h>
#include <dirent.h>
#include <errno.h>
#include <pthread.h>
#include <string.h>
#include <sys/file.h>
#include <time.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdbool.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static NSString *const TSBetaKey = @"OkilumReceiveBetaBuilds";

// Every build follows stable unless the user chose Beta (#1307). Promotion
// re-signs a beta build without rebuilding it, so a beta default here moved
// every stable install to every-merge beta. A choice is the value the
// Settings toggle (or `defaults write`) stored; nothing else ever writes it.
static void TSRegisterChannelDefault(void) {
    [NSUserDefaults.standardUserDefaults registerDefaults:@{TSBetaKey : @NO}];
}

// kind: 0 up to date, 1 update available (text = version), 2 error (text = reason).
typedef void (*TSReport)(int kind, const char *text);
static TSReport TSReporter;
static BOOL TSPreparingAbandoned;
static BOOL TSRetryAfterCycle;
static BOOL TSRetryDownload;
typedef bool (*TSAutomaticAdmission)(bool automatic);
static TSAutomaticAdmission TSAdmitAutomatic;
static void TSSend(int kind, NSString *text) {
    // A queued Retry starts only after the abandoned Sparkle cycle finishes.
    // Until then none of that cycle's late callbacks belongs to the new check,
    // except focus re-checks (12), the stuck-retry notice (15) and a cancelled Quit (16).
    if (TSPreparingAbandoned && kind != 12 && kind != 15 && kind != 16) return;
    if (TSReporter) TSReporter(kind, (text ?: @"").UTF8String);
}

// Foreground metadata checks must use Sparkle's foreground selector, not its
// always-background information probe. This driver never accepts a download.
@interface TSMetadataDriver : NSObject <SPUUserDriver>
@end
@implementation TSMetadataDriver
- (void)showUpdatePermissionRequest:(SPUUpdatePermissionRequest *)request reply:(void (^)(SUUpdatePermissionResponse *))reply {
    // The app already configures automatic checks. Never opt into downloads.
    reply([[SUUpdatePermissionResponse alloc] initWithAutomaticUpdateChecks:YES automaticUpdateDownloading:@NO sendSystemProfile:NO]);
}
- (void)showUserInitiatedUpdateCheckWithCancellation:(void (^)(void))cancellation {}
- (void)showUpdateFoundWithAppcastItem:(SUAppcastItem *)item state:(SPUUserUpdateState *)state reply:(void (^)(SPUUserUpdateChoice))reply { reply(SPUUserUpdateChoiceDismiss); }
- (void)showUpdateReleaseNotesWithDownloadData:(SPUDownloadData *)data {}
- (void)showUpdateReleaseNotesFailedToDownloadWithError:(NSError *)error {}
- (void)showUpdateNotFoundWithError:(NSError *)error acknowledgement:(void (^)(void))acknowledgement { acknowledgement(); }
- (void)showUpdaterError:(NSError *)error acknowledgement:(void (^)(void))acknowledgement { acknowledgement(); }
- (void)showDownloadInitiatedWithCancellation:(void (^)(void))cancellation { cancellation(); }
- (void)showDownloadDidReceiveExpectedContentLength:(uint64_t)length {}
- (void)showDownloadDidReceiveDataOfLength:(uint64_t)length {}
- (void)showDownloadDidStartExtractingUpdate {}
- (void)showExtractionReceivedProgress:(double)progress {}
- (void)showReadyToInstallAndRelaunch:(void (^)(SPUUserUpdateChoice))reply { reply(SPUUserUpdateChoiceSkip); }
- (void)showInstallingUpdateWithApplicationTerminated:(BOOL)terminated retryTerminatingApplication:(void (^)(void))retry {}
- (void)showUpdateInstalledAndRelaunched:(BOOL)relaunched acknowledgement:(void (^)(void))acknowledgement { acknowledgement(); }
- (void)dismissUpdateInstallation {}
@end

// A downloaded update has already passed Sparkle's admission filters. Keep
// that admission only for the same signed item collection, URL and channels.
// Public appcast callbacks expose all item properties, not the raw XML bytes.
// No preference, date or private selector is changed by this receipt.
static NSArray<NSDictionary *> *TSSignedItems(SUAppcast *appcast) {
    if (appcast.signingValidationStatus != SPUAppcastSigningValidationStatusSucceeded) return nil;
    NSMutableArray<NSDictionary *> *items = [NSMutableArray array];
    for (SUAppcastItem *item in appcast.items) {
        if (item.signingValidationStatus != SPUAppcastSigningValidationStatusSucceeded) return nil;
        [items addObject:[item.propertiesDictionary copy]];
    }
    return [items copy];
}
@interface TSAdmission : NSObject
@property(nonatomic, copy) NSArray<NSDictionary *> *items;
@property(nonatomic, copy) NSDictionary *item;
@property(nonatomic, copy) NSString *version;
@property(nonatomic, copy) NSURL *archive;
@property(nonatomic, copy) NSString *feed;
@property(nonatomic, copy) NSSet<NSString *> *channels;
- (BOOL)covers:(SUAppcastItem *)item feed:(NSString *)feed channels:(NSSet<NSString *> *)channels
    signedItems:(NSArray<NSDictionary *> *)items;
@end
@implementation TSAdmission
- (BOOL)covers:(SUAppcastItem *)item feed:(NSString *)feed channels:(NSSet<NSString *> *)channels
    signedItems:(NSArray<NSDictionary *> *)items {
    return self.items != nil && items != nil && [self.items isEqualToArray:items]
        && item.signingValidationStatus == SPUAppcastSigningValidationStatusSucceeded
        && !item.informationOnlyUpdate && !item.majorUpgrade
        && [self.item isEqualToDictionary:item.propertiesDictionary]
        && [self.version isEqualToString:item.versionString] && [self.archive isEqual:item.fileURL]
        && [self.feed isEqualToString:feed] && [self.channels isEqualToSet:channels];
}
@end
static TSAdmission *TSPendingAdmission;
static TSAdmission *TSDownloadedAdmission;
static void TSClearAdmission(void) { TSPendingAdmission = nil; TSDownloadedAdmission = nil; }

// A probe must have its own host identity: probing the installation updater
// resumes its retained installer instead of fetching the feed. Copy the host's
// version/security configuration, but never allow this metadata-only updater to
// download or install anything. Each probe updater is released on completion
// so it cannot retain a second scheduler. Sparkle still selects/filters items.
@interface TSFreshnessProbe : NSObject <SPUUpdaterDelegate>
@property(nonatomic, strong) SPUUpdater *updater;
@property(nonatomic, strong) NSURL *directory;
@property(nonatomic, strong) SUAppcastItem *selected;
@property(nonatomic, copy) void (^completion)(SUAppcastItem *, NSError *);
@property(nonatomic, copy) NSSet<NSString *> *channels;
@property(nonatomic, copy) NSString *feed;
@property(nonatomic) BOOL foreground;
@property(nonatomic, copy) NSArray<NSDictionary *> *signedItems;
- (void)check:(SPUUpdater *)source channels:(NSSet<NSString *> *)channels
  foreground:(BOOL)foreground completion:(void (^)(SUAppcastItem *, NSError *))completion;
@end
@implementation TSFreshnessProbe
- (void)check:(SPUUpdater *)source channels:(NSSet<NSString *> *)channels
  foreground:(BOOL)foreground completion:(void (^)(SUAppcastItem *, NSError *))completion {
    NSAssert(NSThread.isMainThread, @"Sparkle is main-thread only");
    if (self.completion) {
        completion(nil, [NSError errorWithDomain:@"OkilumUpdate" code:6 userInfo:@{NSLocalizedDescriptionKey:@"An update verification is already in progress. Try again."}]);
        return;
    }
    self.foreground = foreground;
    self.channels = channels;
    self.completion = completion;
    self.selected = nil;
    self.signedItems = nil;
    NSError *error = nil;
    if (!self.directory) {
        self.directory = [[NSURL fileURLWithPath:NSTemporaryDirectory() isDirectory:YES]
            URLByAppendingPathComponent:NSUUID.UUID.UUIDString isDirectory:YES];
        NSURL *contents = [self.directory URLByAppendingPathComponent:@"Freshness.bundle/Contents" isDirectory:YES];
        NSMutableDictionary *info = [source.hostBundle.infoDictionary mutableCopy];
        info[@"CFBundleIdentifier"] = [source.hostBundle.bundleIdentifier stringByAppendingString:
            [@".freshness." stringByAppendingString:NSUUID.UUID.UUIDString]];
        // SUDefaultsDomain is Sparkle's supported preference-domain contract.
        // Keep the source's actual skip/rollout (including a not-yet-assigned
        // group) and validation state. Do not invent/copy private preference keys.
        info[@"SUDefaultsDomain"] = [source.hostBundle objectForInfoDictionaryKey:@"SUDefaultsDomain"] ?: source.hostBundle.bundleIdentifier;
        info[@"SUEnableAutomaticChecks"] = @NO;
        info[@"SUAllowsAutomaticUpdates"] = @NO;
        [info removeObjectForKey:@"CFBundleExecutable"];
        if (![[NSFileManager defaultManager] createDirectoryAtURL:contents withIntermediateDirectories:YES attributes:nil error:&error]
            || ![info writeToURL:[contents URLByAppendingPathComponent:@"Info.plist"] error:&error]) {
            [self finish:error]; return;
        }
        // Delta eligibility checks inspect this framework's permissions, size
        // and locales. Point at the real framework rather than an empty bundle.
        NSURL *frameworks = [contents URLByAppendingPathComponent:@"Frameworks" isDirectory:YES];
        if (![[NSFileManager defaultManager] createDirectoryAtURL:frameworks withIntermediateDirectories:YES attributes:nil error:&error]
            || ![[NSFileManager defaultManager] createSymbolicLinkAtURL:[frameworks URLByAppendingPathComponent:@"Sparkle.framework"]
                withDestinationURL:[NSBundle bundleForClass:SPUUpdater.class].bundleURL error:&error]) {
            [self finish:error]; return;
        }
    }
    NSBundle *bundle = [NSBundle bundleWithURL:[self.directory URLByAppendingPathComponent:@"Freshness.bundle"]];
    TSMetadataDriver *driver = [TSMetadataDriver new];
    self.updater = [[SPUUpdater alloc] initWithHostBundle:bundle
        applicationBundle:source.hostBundle userDriver:driver delegate:self];
    self.updater.httpHeaders = source.httpHeaders;
    self.updater.userAgentString = source.userAgentString;
    // The delegate supplies the source's effective URL, including any supported
    // existing preference. No override of signing/validation/selection is used.
    self.feed = source.feedURL.absoluteString;
    if (![self.updater startUpdater:&error]) { [self finish:error]; return; }
    if (foreground) [self.updater checkForUpdates];
    else [self.updater checkForUpdateInformation];
}
- (NSSet<NSString *> *)allowedChannelsForUpdater:(SPUUpdater *)updater { return self.channels; }
- (NSString *)feedURLStringForUpdater:(SPUUpdater *)updater { return self.feed; }
- (BOOL)updaterShouldPromptForPermissionToCheckForUpdates:(SPUUpdater *)updater { return NO; }
- (BOOL)updater:(SPUUpdater *)updater mayPerformUpdateCheck:(SPUUpdateCheck)check error:(NSError **)error {
    if (check == (self.foreground ? SPUUpdateCheckUpdates : SPUUpdateCheckUpdateInformation)) return YES;
    *error = [NSError errorWithDomain:@"OkilumUpdate" code:1 userInfo:@{NSLocalizedDescriptionKey:@"The freshness probe only reads update information."}];
    return NO;
}
- (void)updater:(SPUUpdater *)updater didFinishLoadingAppcast:(SUAppcast *)appcast {
    self.signedItems = TSSignedItems(appcast);
}
- (void)updater:(SPUUpdater *)updater didFindValidUpdate:(SUAppcastItem *)item { self.selected = item; }
- (void)updater:(SPUUpdater *)updater didFinishUpdateCycleForUpdateCheck:(SPUUpdateCheck)check error:(NSError *)error {
    [self finish:error];
}
- (void)finish:(NSError *)error {
    void (^completion)(SUAppcastItem *, NSError *) = self.completion;
    self.completion = nil;
    // Sharing selection preferences must not leave a second updater scheduling
    // background checks. SPUUpdater invalidates its weak-delegate timer on dealloc.
    self.updater = nil;
    if (completion) completion(self.selected, error);
}
- (void)dealloc {
    // The probe lives for the app's lifetime; it never owns canonical data.
    if (_directory) [[NSFileManager defaultManager] removeItemAtURL:_directory error:NULL];
}
@end

static SPUUpdater *TSUpdater;
@class TSUserDriver;
static TSUserDriver *TSDriver;
static TSFreshnessProbe *TSProbe;
static BOOL TSRestartAfterCycle;
static BOOL TSReplacementForeground;
static NSString *TSCycleFailure;
static BOOL TSGuardRequested;
static BOOL TSManualCheck;
static BOOL TSInstallRequested;
static BOOL TSBackgroundDownloads;
static BOOL TSAutomaticChecks = YES;
static BOOL TSCancelledCycle;
static BOOL TSScheduledCheckSkipped;
static BOOL TSInstallOnQuitArmed;
static BOOL TSQuittingForInstall;
// AppKit's applicationShouldTerminate accepted the quit for an update: this
// process ends, so an error that still arrives does not mean it stays open. The
// app's own delegate never answers NSTerminateLater, so nothing takes this back.
static BOOL TSTerminatingForUpdate;
// #3805 / #2679: ordinary Quit was chosen while armed, but the feed already
// offers a newer build. Carry quit intent to the newest verified Ready.
static BOOL TSQuitWhenReady;
// #2679: Restart now was chosen, but the update it was shown for has been
// superseded (or is still downloading). The consent carries over to the newest
// update: Okilum restarts into it as soon as it is verified. Survives Sparkle's
// per-session dismissUpdateInstallation; cleared by cancel, failure or no update.
static BOOL TSRestartWhenReady;
static NSString *const TSDownloadingLatest = @"Downloading the latest update. Okilum will restart into it automatically when it is ready.";
static void TSEndRestartIntent(NSString *reason) {
    if (!TSRestartWhenReady) return;
    TSRestartWhenReady = NO;
    // A real outcome, shown in the single update notice with one action.
    if (reason) TSSend(14, reason);
}
static NSString *const TSNothingNewer = @"No newer update is ready to install. Okilum is up to date.";
static void (^TSQuitAfterCycle)(BOOL);
static BOOL TSReplacingUpdate(void);
static void TSEndReplacement(void);
static BOOL TSRetainsInstallation(void);
static NSSet<NSString *> *TSChannels(void) {
    return [NSUserDefaults.standardUserDefaults boolForKey:TSBetaKey]
        ? [NSSet setWithObjects:@"stable", @"beta", nil] : [NSSet setWithObject:@"stable"];
}
// #3769: a local Sprint build is numbered just above the published feed, so a
// hosted beta of an OLDER main commit that finishes later carries a higher
// build number. Sprint records the main commits its build already contains
// (OkilumSourceAncestors); an offered item whose exact okilum:source is one of
// them is older code whatever its version. Builds without the key (hosted
// betas, whose feed order the publisher keeps monotonic) and items without a
// source are unaffected. Sparkle still owns every other selection rule.
static NSString *const TSAncestorsKey = @"OkilumSourceAncestors";
static const NSInteger TSOlderSourceCode = 8;
static BOOL TSOlderSource(NSBundle *host, SUAppcastItem *item) {
    id source = item.propertiesDictionary[@"okilum:source"];
    id ancestors = [host objectForInfoDictionaryKey:TSAncestorsKey];
    if (![source isKindOfClass:NSString.class] || ![ancestors isKindOfClass:NSArray.class]) return NO;
    NSString *commit = [source stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet].lowercaseString;
    return commit.length == 40 && [ancestors containsObject:commit];
}
static NSError *TSOlderSourceError(void) {
    return [NSError errorWithDomain:@"OkilumUpdate" code:TSOlderSourceCode userInfo:@{NSLocalizedDescriptionKey:
        @"The offered update is built from older code than this build. Nothing was installed."}];
}
static BOOL TSIsOlderSourceError(NSError *error) {
    return [error.domain isEqualToString:@"OkilumUpdate"] && error.code == TSOlderSourceCode;
}
static void TSCheckFreshness(SUAppcastItem *item, BOOL foreground, void (^completion)(BOOL, NSError *)) {
    NSSet<NSString *> *channels = TSChannels();
    NSString *feed = TSUpdater.feedURL.absoluteString;
    TSAdmission *admission = TSDownloadedAdmission;
    [TSProbe check:TSUpdater channels:channels foreground:foreground completion:^(SUAppcastItem *selected, NSError *error) {
        // Also covers an installer inherited from an earlier build: Sparkle
        // resumes it without consulting shouldProceedWithUpdate.
        if (TSOlderSource(TSUpdater.hostBundle, item)) {
            completion(NO, TSOlderSourceError());
            return;
        }
        if (![channels isEqualToSet:TSChannels()] || ![feed isEqualToString:TSUpdater.feedURL.absoluteString])
            error = [NSError errorWithDomain:@"OkilumUpdate" code:5 userInfo:@{NSLocalizedDescriptionKey:@"The update channel changed during verification. Check again."}];
        if (admission && (![admission.feed isEqualToString:feed] || ![admission.channels isEqualToSet:channels]))
            error = [NSError errorWithDomain:@"OkilumUpdate" code:5 userInfo:@{NSLocalizedDescriptionKey:@"The update channel or URL changed after download. Check again."}];
        // A no-update result is not a fetch/parse/signature failure. Only a
        // receipt from a real download can preserve the previous admission;
        // fresh discovery still uses Sparkle's current eligibility unchanged.
        BOOL noUpdate = [error.domain isEqualToString:SUSparkleErrorDomain] && error.code == SUNoUpdateError;
        BOOL notSuperseded = !selected || [SUStandardVersionComparator.defaultComparator
            compareVersion:selected.versionString toVersion:item.versionString] != NSOrderedDescending;
        if ((!error || noUpdate) && notSuperseded && admission && admission == TSDownloadedAdmission
            && [admission covers:item feed:TSUpdater.feedURL.absoluteString channels:TSChannels()
                signedItems:TSProbe.signedItems]) {
            completion(YES, nil);
            return;
        }
        if (!error && !selected) error = [NSError errorWithDomain:@"OkilumUpdate" code:2
            userInfo:@{NSLocalizedDescriptionKey:@"The update is no longer available on this channel. Check for updates again."}];
        NSComparisonResult comparison = [SUStandardVersionComparator.defaultComparator compareVersion:selected.versionString ?: @"" toVersion:item.versionString];
        if (!error && comparison == NSOrderedAscending)
            error = [NSError errorWithDomain:@"OkilumUpdate" code:3
                userInfo:@{NSLocalizedDescriptionKey:@"The current feed is older than the downloaded update. Nothing was installed."}];
        if (!error && comparison == NSOrderedSame && (![selected.fileURL isEqual:item.fileURL]
            || ![selected.propertiesDictionary[@"enclosure"] isEqual:item.propertiesDictionary[@"enclosure"]]))
            error = [NSError errorWithDomain:@"OkilumUpdate" code:7
                userInfo:@{NSLocalizedDescriptionKey:@"The downloaded update's archive changed. Nothing was installed."}];
        completion(!error && comparison == NSOrderedSame, error);
    }];
}

@interface TSUpdaterDelegate : NSObject <SPUUpdaterDelegate>
@property(nonatomic, copy) NSArray<NSDictionary *> *signedItems;
@property(nonatomic, copy) NSString *feed;
@property(nonatomic, copy) NSSet<NSString *> *channels;
@end
@implementation TSUpdaterDelegate
- (BOOL)updater:(SPUUpdater *)updater mayPerformUpdateCheck:(SPUUpdateCheck)check error:(NSError **)error {
    // Explicit Install and freshness-driven replacements retain their intent.
    // A native scheduled check shares the focus/timer throttle; probing must
    // never race a retained installation or the isolated metadata updater.
    if (check == SPUUpdateCheckUpdatesInBackground && !TSInstallRequested && !TSReplacingUpdate()) {
        if (TSRetainsInstallation() || TSProbe.completion || TSManualCheck || (TSAdmitAutomatic && !TSAdmitAutomatic(true))) {
            TSScheduledCheckSkipped = YES;
            return NO;
        }
        TSSend(9, nil);
    } else if (TSAdmitAutomatic) {
        // A user-initiated download also postpones automatic discovery, but is
        // never throttled. This does not touch signed freshness probes.
        TSAdmitAutomatic(false);
    }
    return YES;
}
// Stable items carry the "stable" channel, so builds that predate this bridge
// (which only allowed "stable") keep seeing them.
- (NSSet<NSString *> *)allowedChannelsForUpdater:(SPUUpdater *)updater {
    return TSChannels();
}
- (void)updater:(SPUUpdater *)updater didFinishLoadingAppcast:(SUAppcast *)appcast {
    TSClearAdmission();
    self.signedItems = TSSignedItems(appcast);
    self.feed = updater.feedURL.absoluteString;
    self.channels = TSChannels();
}
// Refused before the user driver is shown the item, so nothing is offered,
// downloaded or armed; the cycle then reports "up to date" (#3769).
- (BOOL)updater:(SPUUpdater *)updater shouldProceedWithUpdate:(SUAppcastItem *)item
    updateCheck:(SPUUpdateCheck)check error:(NSError * __autoreleasing *)error {
    if (!TSOlderSource(updater.hostBundle, item)) return YES;
    if (error) *error = TSOlderSourceError();
    return NO;
}
- (void)updater:(SPUUpdater *)updater didFindValidUpdate:(SUAppcastItem *)item {
    TSPendingAdmission = nil;
    if (self.signedItems && item.signingValidationStatus == SPUAppcastSigningValidationStatusSucceeded
        && !item.informationOnlyUpdate && !item.majorUpgrade) {
        TSAdmission *admission = [TSAdmission new];
        admission.items = self.signedItems;
        admission.item = item.propertiesDictionary;
        admission.version = item.versionString;
        admission.archive = item.fileURL;
        admission.feed = self.feed;
        admission.channels = self.channels;
        TSPendingAdmission = admission;
    }
    TSSend(1, item.displayVersionString);
}
- (void)updater:(SPUUpdater *)updater didDownloadUpdate:(SUAppcastItem *)item {
    TSDownloadedAdmission = [TSPendingAdmission covers:item feed:updater.feedURL.absoluteString
        channels:TSChannels() signedItems:self.signedItems] ? TSPendingAdmission : nil;
    TSPendingAdmission = nil;
}
- (void)updater:(SPUUpdater *)updater didFinishUpdateCycleForUpdateCheck:(SPUUpdateCheck)check error:(NSError *)error {
    // Sparkle has released its old driver and cleared sessionInProgress here.
    // Start the replacement before returning: otherwise Sparkle's automatic
    // scheduler reserves a session for interval discovery, and a queued check
    // is ignored. This is cycle completion, never a user-driver reply.
    BOOL restart = TSRestartAfterCycle && !error;
    BOOL retry = TSRetryAfterCycle;
    BOOL retryDownload = TSRetryDownload;
    TSRetryAfterCycle = NO;
    TSRetryDownload = NO;
    if (TSRestartAfterCycle && error) {
        // No replacement will start: a carried-over Restart cannot continue.
        TSEndReplacement();
        TSEndRestartIntent(error.localizedDescription ?: @"The latest update could not be downloaded. Check for updates again.");
    }
    TSCancelledCycle = NO;
    TSScheduledCheckSkipped = NO;
    TSRestartAfterCycle = NO;
    if (TSCycleFailure) { TSSend(2, TSCycleFailure); TSCycleFailure = nil; }
    TSPreparingAbandoned = NO;
    if (TSQuitAfterCycle) {
        // Skip/cancellation must finish its IPC cleanup before the process
        // exits, otherwise Sparkle's retained installer can install on quit.
        void (^quit)(BOOL) = TSQuitAfterCycle; TSQuitAfterCycle = nil;
        dispatch_async(dispatch_get_main_queue(), ^{ quit(YES); });
    } else if (retry) {
        // The explicit Retry becomes visible only now, when its new cycle can
        // actually run. Checking also reopens Rust's timed-out attempt state.
        TSSend(9, nil);
        TSInstallRequested = retryDownload;
        [updater checkForUpdates];
    } else if (restart) {
        if (TSReplacementForeground) [updater checkForUpdates];
        else [updater checkForUpdatesInBackground];
    }
}
- (void)updaterDidNotFindUpdate:(SPUUpdater *)updater {
    TSInstallRequested = NO;
    TSQuitWhenReady = NO;
    TSEndRestartIntent(TSNothingNewer);
    TSSend(0, nil);
}
- (void)updater:(SPUUpdater *)updater didAbortWithError:(NSError *)error {
    if (TSCancelledCycle || TSScheduledCheckSkipped || TSPreparingAbandoned) return;
    // "No update" can also arrive as an error; it is not a failure. An older
    // source refused at discovery means this build is already newer.
    if (([error.domain isEqualToString:SUSparkleErrorDomain] && error.code == SUNoUpdateError)
        || TSIsOlderSourceError(error)) {
        TSInstallRequested = NO;
        TSQuitWhenReady = NO;
        TSEndRestartIntent(TSNothingNewer);
        TSSend(0, nil);
    } else {
        // A replacement scheduled by this cycle keeps the restart intent.
        if (!TSRestartAfterCycle) {
            TSQuitWhenReady = NO;
            TSEndRestartIntent(nil);
        }
        TSSend(2, error.localizedDescription);
    }
}
@end

// The first run of a published (notarized) build on a Mac waits 1.1-1.4 s
// before main() for a system policy check (#3797). The person sees an app that
// does not open. Sparkle's own Gatekeeper scan does not cover it, and a build
// signed on the same Mac does not show it. Run the verified, unpacked update
// once while this version is still in use; the result stays with the files
// when Sparkle swaps them in.
// At Ready the payload Sparkle verified is always unpacked here, so a single
// match is that payload. With a second build of the same version, or anything
// here that cannot be read, there is no telling which one it is: run neither.
static NSURL *TSStagedBundle(NSBundle *host, NSString *version) {
    NSFileManager *files = NSFileManager.defaultManager;
    NSURL *caches = [files URLForDirectory:NSCachesDirectory inDomain:NSUserDomainMask
                         appropriateForURL:nil create:NO error:nil];
    if (!caches || !host.bundleIdentifier) return nil;
    NSURL *root = [[caches.URLByResolvingSymlinksInPath URLByAppendingPathComponent:host.bundleIdentifier]
        URLByAppendingPathComponent:@"org.sparkle-project.Sparkle/Installation"];
    // Installation/<random>/<random>/Okilum.app
    NSArray<NSURL *> *level = @[root];
    for (int depth = 0; depth < 3; depth++) {
        NSMutableArray<NSURL *> *next = [NSMutableArray array];
        for (NSURL *directory in level) {
            NSNumber *isDirectory = nil;
            if (![directory getResourceValue:&isDirectory forKey:NSURLIsDirectoryKey error:nil]) return nil;
            if (!isDirectory.boolValue) continue;
            NSArray<NSURL *> *entries = [files contentsOfDirectoryAtURL:directory
                includingPropertiesForKeys:@[NSURLIsDirectoryKey] options:0 error:nil];
            if (!entries) return nil;
            [next addObjectsFromArray:entries];
        }
        level = next;
    }
    NSURL *match = nil;
    for (NSURL *candidate in level) {
        if (![candidate.pathExtension isEqualToString:@"app"]) continue;
        if (![candidate.URLByResolvingSymlinksInPath.path isEqualToString:candidate.path]) return nil;
        NSDictionary *info = [NSDictionary dictionaryWithContentsOfURL:
            [candidate URLByAppendingPathComponent:@"Contents/Info.plist"] error:nil];
        if (!info) return nil;
        if (![info[@"CFBundleIdentifier"] isEqual:host.bundleIdentifier]
            || ![info[@"CFBundleVersion"] isEqual:version]) continue;
        if (match) return nil;
        match = candidate;
    }
    return match;
}
// The running app's designated requirement: its identifier and Developer ID team.
static SecRequirementRef TSCopyHostRequirement(void) {
    SecCodeRef host = NULL;
    SecStaticCodeRef file = NULL;
    SecRequirementRef requirement = NULL;
    if (SecCodeCopySelf(kSecCSDefaultFlags, &host) == errSecSuccess
        && SecCodeCopyStaticCode(host, kSecCSDefaultFlags, &file) == errSecSuccess)
        SecCodeCopyDesignatedRequirement(file, kSecCSDefaultFlags, &requirement);
    if (file) CFRelease(file);
    if (host) CFRelease(host);
    return requirement;
}
static NSDictionary *TSCodeInformation(SecStaticCodeRef code) {
    CFDictionaryRef information = NULL;
    if (SecCodeCopySigningInformation(code, kSecCSDefaultFlags, &information) != errSecSuccess) return nil;
    return CFBridgingRelease(information);
}
// The code directory hash that names this exact build.
static NSData *TSBundleIdentity(NSURL *bundle) {
    SecStaticCodeRef code = NULL;
    if (SecStaticCodeCreateWithPath((__bridge CFURLRef)bundle, kSecCSDefaultFlags, &code) != errSecSuccess) return nil;
    NSData *identity = TSCodeInformation(code)[(__bridge NSString *)kSecCodeInfoUnique];
    CFRelease(code);
    return identity;
}
// The check is on the process, before its first instruction: validly signed by
// this app's team, the very build that was selected, and of the offered version.
// So a file replaced after the selection does not run. Whoever can write to this
// folder already runs as this user; only builds this team signed get this far.
static BOOL TSProcessSatisfies(pid_t pid, SecRequirementRef requirement, NSData *identity, NSString *version) {
    SecCodeRef code = NULL;
    NSDictionary *attributes = @{(__bridge NSString *)kSecGuestAttributePid : @(pid)};
    BOOL valid = SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attributes, kSecCSDefaultFlags, &code) == errSecSuccess
        && SecCodeCheckValidity(code, kSecCSDefaultFlags, requirement) == errSecSuccess;
    if (valid) {
        NSDictionary *information = TSCodeInformation((SecStaticCodeRef)code);
        NSDictionary *info = information[(__bridge NSString *)kSecCodeInfoPList];
        valid = [information[(__bridge NSString *)kSecCodeInfoUnique] isEqual:identity]
            && [info[@"CFBundleVersion"] isEqual:version];
    }
    if (code) CFRelease(code);
    return valid;
}
// Starts nothing unless every step succeeds. `group` 0 makes a new process group.
static pid_t TSSpawn(char *const arguments[], char *const variables[], int input, pid_t group, short flags) {
    posix_spawnattr_t attributes;
    posix_spawn_file_actions_t files;
    pid_t pid = -1;
    if (posix_spawnattr_init(&attributes) != 0) return -1;
    if (posix_spawn_file_actions_init(&files) == 0) {
        if (posix_spawnattr_setflags(&attributes, flags | POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_CLOEXEC_DEFAULT) != 0
            || posix_spawnattr_setpgroup(&attributes, group) != 0
            || (input >= 0 ? posix_spawn_file_actions_adddup2(&files, input, STDIN_FILENO)
                           : posix_spawn_file_actions_addopen(&files, STDIN_FILENO, "/dev/null", O_RDONLY, 0)) != 0
            || posix_spawn_file_actions_addopen(&files, STDOUT_FILENO, "/dev/null", O_WRONLY, 0) != 0
            || posix_spawn_file_actions_addopen(&files, STDERR_FILENO, "/dev/null", O_WRONLY, 0) != 0
            || posix_spawn(&pid, arguments[0], &files, &attributes, arguments, variables) != 0) pid = -1;
        posix_spawn_file_actions_destroy(&files);
    }
    posix_spawnattr_destroy(&attributes);
    return pid;
}
static pid_t TSSpawnSuspended(NSString *executable, NSURL *state, pid_t group) {
    // `--build-info` prints and exits: no window, no AppKit. With its own state
    // directory, and none of this process's OKILUM_ overrides, it neither reads
    // nor writes this profile.
    NSMutableArray<NSString *> *environment = [NSMutableArray array];
    [NSProcessInfo.processInfo.environment enumerateKeysAndObjectsUsingBlock:^(NSString *key, NSString *value, BOOL *stop) {
        if (![key hasPrefix:@"OKILUM_"] && ![key hasPrefix:@"DYLD_"])
            [environment addObject:[NSString stringWithFormat:@"%@=%@", key, value]];
    }];
    [environment addObject:[@"OKILUM_STATE_DIR=" stringByAppendingString:state.path]];
    char **variables = calloc(environment.count + 1, sizeof(char *));
    if (!variables) return -1;
    for (NSUInteger i = 0; i < environment.count; i++) variables[i] = (char *)environment[i].UTF8String;
    char *arguments[] = {(char *)executable.fileSystemRepresentation, "--build-info", NULL};
    pid_t pid = TSSpawn(arguments, variables, -1, group, POSIX_SPAWN_START_SUSPENDED);
    free(variables);
    return pid;
}
// One run belongs to one Ready update. Its guard is a shell that waits on a pipe
// only this process holds and then kills its process group, which the update
// joins. So the update cannot outlive this process, suspended or stalled,
// however this process ends. The lock is never held across a spawn: cancel, a
// new cycle and Quit do not wait for one.
static pthread_mutex_t TSWarmLock = PTHREAD_MUTEX_INITIALIZER;
static NSUInteger TSWarmTicket;
static int TSWarmPipe = -1;
static NSUInteger TSEndWarmRun(void) {
    pthread_mutex_lock(&TSWarmLock);
    if (TSWarmPipe >= 0) close(TSWarmPipe);
    TSWarmPipe = -1;
    NSUInteger ticket = ++TSWarmTicket;
    pthread_mutex_unlock(&TSWarmLock);
    return ticket;
}
static BOOL TSWarmRunCurrent(NSUInteger ticket) {
    pthread_mutex_lock(&TSWarmLock);
    BOOL current = ticket == TSWarmTicket;
    pthread_mutex_unlock(&TSWarmLock);
    return current;
}
// A fifo, because pipe() cannot make its ends close-on-exec in one step: a
// process started elsewhere in between would keep the guard waiting.
static BOOL TSOpenWarmPipe(NSURL *state, int ends[2]) {
    const char *path = [state URLByAppendingPathComponent:@"guard"].fileSystemRepresentation;
    if (mkfifo(path, 0600) != 0) return NO;
    ends[0] = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    ends[1] = ends[0] >= 0 ? open(path, O_WRONLY | O_CLOEXEC) : -1;
    unlink(path);
    if (ends[1] >= 0 && fcntl(ends[0], F_SETFL, 0) == 0) return YES;    // the guard's read blocks
    if (ends[0] >= 0) close(ends[0]);
    if (ends[1] >= 0) close(ends[1]);
    return NO;
}
static pid_t TSStartWarmGuard(NSUInteger ticket, NSURL *state) {
    int ends[2];
    if (!TSOpenWarmPipe(state, ends)) return -1;
    char *arguments[] = {"/bin/sh", "-c", "read _; kill -9 0", NULL};
    char *variables[] = {NULL};
    pid_t guard = TSSpawn(arguments, variables, ends[0], 0, 0);
    close(ends[0]);
    pthread_mutex_lock(&TSWarmLock);
    if (guard > 0 && ticket == TSWarmTicket) TSWarmPipe = ends[1];
    else close(ends[1]);
    pthread_mutex_unlock(&TSWarmLock);
    return guard;
}
static BOOL TSResumeWarmRun(NSUInteger ticket, pid_t pid) {
    pthread_mutex_lock(&TSWarmLock);
    BOOL resumed = ticket == TSWarmTicket && kill(pid, SIGCONT) == 0;
    pthread_mutex_unlock(&TSWarmLock);
    return resumed;
}
static double TSUptimeMs(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1e6; }
// #4504: remove the contents of an already-opened directory without ever
// following symlinks, leaving that directory descriptor or entering a volume
// mounted inside it.
static void TSRemoveDirectoryContents(int dirfd, dev_t device, int depth) {
    if (depth > 16) return;
    int copy = fcntl(dirfd, F_DUPFD_CLOEXEC, 0);
    if (copy < 0) return;
    DIR *dir = fdopendir(copy);
    if (!dir) { close(copy); return; }
    for (struct dirent *entry = readdir(dir); entry; entry = readdir(dir)) {
        if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0) continue;
        struct stat st;
        if (fstatat(dirfd, entry->d_name, &st, AT_SYMLINK_NOFOLLOW) != 0 || st.st_dev != device) continue;
        if (S_ISDIR(st.st_mode)) {
            int child = openat(dirfd, entry->d_name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
            struct stat opened;
            if (child >= 0) {
                if (fstat(child, &opened) == 0 && opened.st_dev == device)
                    TSRemoveDirectoryContents(child, device, depth + 1);
                close(child);
                unlinkat(dirfd, entry->d_name, AT_REMOVEDIR);
            }
        } else {
            unlinkat(dirfd, entry->d_name, 0);
        }
    }
    closedir(dir);
}
static const char TSWarmPrefix[] = "okilum-update-warm-";
// Exactly the name TSRunOnce gives its folder. A name that only begins like it,
// such as a copy somebody made, is not ours to delete.
static BOOL TSIsWarmRunName(const char *name) {
    if (strncmp(name, TSWarmPrefix, sizeof(TSWarmPrefix) - 1) != 0) return NO;
    NSString *identifier = [NSString stringWithUTF8String:name + sizeof(TSWarmPrefix) - 1];
    return identifier && [[[NSUUID alloc] initWithUUIDString:identifier].UUIDString isEqualToString:identifier];
}
// #4504: sweep ended warm-run folders left behind when an earlier process quit
// before its background thread deleted them. Never touches live runs (locked
// via flock), symlinks, or anything outside the user's temporary directory.
#define TS_HAS_SWEEP_WARM_RUNS 1
static void TSSweepWarmRuns(void) {
    const char *tempPath = NSTemporaryDirectory().fileSystemRepresentation;
    if (!tempPath || !tempPath[0]) return;
    int tempfd = open(tempPath, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (tempfd < 0) return;
    struct stat temp;
    if (fstat(tempfd, &temp) != 0) { close(tempfd); return; }
    int copy = fcntl(tempfd, F_DUPFD_CLOEXEC, 0);
    DIR *dir = copy >= 0 ? fdopendir(copy) : NULL;
    if (!dir) {
        if (copy >= 0) close(copy);
        close(tempfd);
        return;
    }
    uid_t me = geteuid();
    time_t now = time(NULL);
    for (struct dirent *entry = readdir(dir); entry; entry = readdir(dir)) {
        if (!TSIsWarmRunName(entry->d_name)) continue;
        struct stat st;
        if (fstatat(tempfd, entry->d_name, &st, AT_SYMLINK_NOFOLLOW) != 0) continue;
        if (!S_ISDIR(st.st_mode) || st.st_uid != me || st.st_dev != temp.st_dev) continue;
        int entryfd = openat(tempfd, entry->d_name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        if (entryfd < 0) continue;
        struct stat est;
        if (fstat(entryfd, &est) != 0 || est.st_uid != me || est.st_dev != temp.st_dev) { close(entryfd); continue; }
        int lockfd = openat(entryfd, "lock", O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
        BOOL removable = NO;
        if (lockfd >= 0) {
            struct stat lst;
            removable = fstat(lockfd, &lst) == 0 && S_ISREG(lst.st_mode) && lst.st_uid == me
                && flock(lockfd, LOCK_EX | LOCK_NB) == 0;
        } else if (errno == ENOENT) {
            // From a version without the lock, or a run about to take it.
            removable = now - est.st_mtime >= 24 * 60 * 60;
        }
        if (removable) {
            TSRemoveDirectoryContents(entryfd, temp.st_dev, 0);
            unlinkat(tempfd, entry->d_name, AT_REMOVEDIR);
        }
        if (lockfd >= 0) close(lockfd);
        close(entryfd);
    }
    closedir(dir);
    close(tempfd);
}
// Only this thread reaps the two children, so their ids stay valid until then.
static BOOL TSRunOnce(NSUInteger ticket, NSURL *bundle, NSString *executable, NSString *version) {
    TSSweepWarmRuns();
    NSFileManager *files = NSFileManager.defaultManager;
    NSURL *state = [[NSURL fileURLWithPath:NSTemporaryDirectory() isDirectory:YES]
        URLByAppendingPathComponent:[@(TSWarmPrefix) stringByAppendingString:NSUUID.UUID.UUIDString]];
    SecRequirementRef requirement = TSCopyHostRequirement();
    NSData *identity = TSBundleIdentity(bundle);
    BOOL finished = NO;
    int lockFd = -1;
    if (requirement && identity && [files createDirectoryAtURL:state withIntermediateDirectories:YES attributes:nil error:nil]) {
        const char *lockPath = [state URLByAppendingPathComponent:@"lock"].fileSystemRepresentation;
        // Created and locked in one step: a sweep never finds it unlocked.
        lockFd = open(lockPath, O_CREAT | O_EXCL | O_EXLOCK | O_NONBLOCK | O_RDWR | O_CLOEXEC | O_NOFOLLOW, 0600);
        if (lockFd >= 0) {
            double started = TSUptimeMs();
            pid_t guard = TSStartWarmGuard(ticket, state);
            pid_t pid = guard > 0 && TSWarmRunCurrent(ticket) ? TSSpawnSuspended([bundle.path stringByAppendingPathComponent:
                [@"Contents/MacOS" stringByAppendingPathComponent:executable]], state, guard) : -1;
            if (pid > 0) {
                BOOL resumed = TSProcessSatisfies(pid, requirement, identity, version) && TSResumeWarmRun(ticket, pid);
                if (!resumed) kill(pid, SIGKILL);
                double running = TSUptimeMs();
                int status = 0;
                pid_t reaped = 0;
                while ((reaped = waitpid(pid, &status, WNOHANG)) == 0 || (reaped < 0 && errno == EINTR)) {
                    if (!TSWarmRunCurrent(ticket) || TSUptimeMs() - running > 30000) kill(pid, SIGKILL);
                    usleep(20000);
                }
                finished = resumed && reaped == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0;
                NSLog(@"Okilum update %@ %@ before install: %.0f ms", version,
                    finished ? @"ran once" : @"did not run", TSUptimeMs() - started);
            }
            if (guard > 0) {
                kill(guard, SIGKILL);
                while (waitpid(guard, NULL, 0) < 0 && errno == EINTR) {}
            }
            pthread_mutex_lock(&TSWarmLock);
            if (ticket == TSWarmTicket && TSWarmPipe >= 0) { close(TSWarmPipe); TSWarmPipe = -1; }
            pthread_mutex_unlock(&TSWarmLock);
        }
    }
    if (requirement) CFRelease(requirement);
    [files removeItemAtURL:state error:nil];
    if (lockFd >= 0) close(lockFd);
    return finished;
}
static void TSWarmStagedUpdate(NSString *version) {
    NSCAssert(NSThread.isMainThread, @"Sparkle is main-thread only");
    NSBundle *host = TSUpdater.hostBundle;
    NSString *executable = host.executableURL.lastPathComponent;
    NSUInteger ticket = TSEndWarmRun();
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
        NSURL *bundle = TSStagedBundle(host, version);
        if (bundle && executable) TSRunOnce(ticket, bundle, executable, version);
    });
}

@interface TSTerminationDelegate : NSObject <NSApplicationDelegate>
@property(nonatomic, strong) id<NSApplicationDelegate> original;
@property(nonatomic) BOOL verifiedQuit;
@end
static TSTerminationDelegate *TSTermination;

// Public continuations only: About is the sole owner of progress and choices.
@interface TSUserDriver : TSMetadataDriver
@property(nonatomic, copy) void (^cancellation)(void);
@property(nonatomic) uint64_t expected;
@property(nonatomic) uint64_t received;
@property(nonatomic, copy) void (^restartReply)(SPUUserUpdateChoice);
@property(nonatomic, copy) void (^retryTermination)(void);
@property(nonatomic, strong) SUAppcastItem *item;
@property(nonatomic) BOOL verifying;
@property(nonatomic) BOOL verifiedRestart;
@property(nonatomic) BOOL restartRequested;
@property(nonatomic) BOOL replacing;
@property(nonatomic) BOOL preparing;
@property(nonatomic) BOOL foreground;
@property(nonatomic) NSUInteger generation;
@property(nonatomic, copy) void (^quitReply)(BOOL);
- (void)cancel;
- (void)verifyQuit:(void (^)(BOOL))reply;
- (void)requestRestart;
- (void)requestQuitInstall;
- (void)watchVerification:(NSUInteger)generation;
- (void)presentReady:(void (^)(SPUUserUpdateChoice))reply;
- (void)presentUpdate:(SUAppcastItem *)item state:(SPUUserUpdateState *)state reply:(void (^)(SPUUserUpdateChoice))reply;
- (void)cancelForReplacement:(void (^)(SPUUserUpdateChoice))reply error:(NSError *)error;
@end
@implementation TSUserDriver
- (void)showUserInitiatedUpdateCheckWithCancellation:(void (^)(void))cancellation {
    self.cancellation = cancellation;
    TSSend(9, nil);
}
- (void)showUpdateNotFoundWithError:(NSError *)error acknowledgement:(void (^)(void))acknowledgement {
    TSEndRestartIntent(TSNothingNewer);
    TSSend(0, nil); acknowledgement();
}
- (void)showUpdaterError:(NSError *)error acknowledgement:(void (^)(void))acknowledgement {
    if (TSIsOlderSourceError(error)) {
        // Discovery refusal (#3769): nothing newer than this build.
        TSInstallRequested = NO;
        TSQuitWhenReady = NO;
        TSEndRestartIntent(TSNothingNewer);
        TSSend(0, nil); acknowledgement();
        return;
    }
    if (!TSCancelledCycle && !TSScheduledCheckSkipped && !TSPreparingAbandoned) {
        if (!TSRestartAfterCycle) TSEndRestartIntent(nil);
        TSSend(2, error.localizedDescription);
    }
    acknowledgement();
}
- (void)showInstallingUpdateWithApplicationTerminated:(BOOL)terminated retryTerminatingApplication:(void (^)(void))retry {
    NSAssert(NSThread.isMainThread, @"Sparkle is main-thread only");
    if (TSPreparingAbandoned) return;
    // Sparkle explicitly permits repeated use; each attempt still needs a new
    // user action, signed freshness and the final Rust editor guard.
    self.retryTermination = terminated ? nil : retry;
    TSSend(terminated ? 6 : 10, nil);
}
- (void)cancel {
    NSAssert(NSThread.isMainThread, @"Sparkle is main-thread only");
    void (^cancellation)(void) = self.cancellation;
    void (^ready)(SPUUserUpdateChoice) = self.restartReply;
    if (!cancellation && !ready) return;
    TSEndWarmRun();
    TSCancelledCycle = YES;
    TSInstallRequested = NO;
    TSRestartAfterCycle = NO;
    TSRestartWhenReady = NO;
    TSQuitWhenReady = NO;
    TSQuittingForInstall = NO;
    self.replacing = NO;
    [self dismissUpdateInstallation]; // invalidate in-flight freshness first
    if (ready) ready(SPUUserUpdateChoiceSkip);
    else cancellation();
    TSSend(7, nil);
}
- (void)showUpdateFoundWithAppcastItem:(SUAppcastItem *)item state:(SPUUserUpdateState *)state reply:(void (^)(SPUUserUpdateChoice))reply {
    if (TSPreparingAbandoned) { reply(SPUUserUpdateChoiceSkip); return; }
    self.cancellation = nil;
    self.item = item;
    self.foreground = state.userInitiated;
    // A pre-existing installer (from a previous build) also enters the hook.
    if (state.stage == SPUUserUpdateStageInstalling) {
        [self showReadyToInstallAndRelaunch:reply]; return;
    }
    [self presentUpdate:item state:state reply:reply];
}
- (void)presentUpdate:(SUAppcastItem *)item state:(SPUUserUpdateState *)state reply:(void (^)(SPUUserUpdateChoice))reply {
    // Background mode uses this same silent download/Ready path as an explicit
    // Download click. The Ready continuation is never consumed automatically.
    if ((self.replacing || TSInstallRequested || TSBackgroundDownloads || TSRestartWhenReady) && !item.informationOnlyUpdate && !item.majorUpgrade
        && item.signingValidationStatus != SPUAppcastSigningValidationStatusFailed) {
        self.replacing = NO;
        TSInstallRequested = NO;
        reply(SPUUserUpdateChoiceInstall);
    } else {
        self.replacing = NO;
        TSInstallRequested = NO;
        if (item.informationOnlyUpdate || item.majorUpgrade || item.signingValidationStatus == SPUAppcastSigningValidationStatusFailed) {
            TSEndRestartIntent(nil);
            TSSend(2, @"This update requires a separate upgrade or cannot be verified. Nothing was installed.");
        }
        reply(SPUUserUpdateChoiceDismiss);
    }
}
- (void)cancelForReplacement:(void (^)(SPUUserUpdateChoice))reply error:(NSError *)error {
    // Superseded (no error): a newer update replaces this one. A Restart the
    // user already chose carries over and continues when the newest update is
    // verified (#2679); the single notice says so. An error ends the attempt.
    BOOL intent = self.restartRequested || TSRestartWhenReady || TSQuitWhenReady;
    if (intent && error) {
        TSRestartWhenReady = NO;
        TSQuitWhenReady = NO;
        TSSend(14, error.localizedDescription);
    } else if (intent) {
        if (TSQuitWhenReady) TSSend(13, @"Downloading the latest update. Okilum will quit and install it when it is ready.");
        else {
            TSRestartWhenReady = YES;
            TSSend(13, TSDownloadingLatest);
        }
    }
    self.restartRequested = NO;
    self.restartReply = nil;
    self.retryTermination = nil;
    self.verifiedRestart = NO;
    TSGuardRequested = NO;
    TSInstallOnQuitArmed = NO;
    if (self.quitReply) { void (^quit)(BOOL) = self.quitReply; self.quitReply = nil; quit(NO); }
    TSEndWarmRun();
    TSRestartAfterCycle = error == nil;
    TSReplacementForeground = self.foreground;
    self.replacing = error == nil;
    TSCycleFailure = error.localizedDescription;
    // At Ready this cancels installation without recording a user skip.
    // Sparkle removes the old archive/installer; we never delete its files.
    reply(SPUUserUpdateChoiceSkip);
}
- (void)showDownloadInitiatedWithCancellation:(void (^)(void))cancellation {
    self.preparing = YES;
    self.expected = 0; self.received = 0;
    TSSend(3, @"");
    self.cancellation = cancellation;
}
- (void)showDownloadDidReceiveExpectedContentLength:(uint64_t)length {
    self.expected = length;
}
- (void)showDownloadDidReceiveDataOfLength:(uint64_t)length {
    self.received += length;
    if (self.expected) TSSend(3, [NSString stringWithFormat:@"%u", (unsigned)MIN(100.0, 100.0 * self.received / self.expected)]);
}
- (void)showDownloadDidStartExtractingUpdate {
    self.preparing = YES;
    TSSend(4, nil);
    self.cancellation = nil;
}
- (void)showReadyToInstallAndRelaunch:(void (^)(SPUUserUpdateChoice))reply {
    self.restartReply = reply;
    if (TSQuitAfterCycle || TSPreparingAbandoned) {
        // Extraction has no cancellation callback. At Ready, Skip the installer
        // and let cycle completion release a pending Quit or start a fresh Retry.
        [self cancel]; return;
    }
    self.verifying = YES;
    NSUInteger generation = ++self.generation;
    TSSend(4, nil);
    __weak TSUserDriver *weakSelf = self;
    TSCheckFreshness(self.item, self.foreground, ^(BOOL current, NSError *error) {
        TSUserDriver *driver = weakSelf;
        if (!driver || driver.generation != generation || TSPreparingAbandoned) return;
        driver.verifying = NO;
        driver.preparing = NO;
        if (!current) { [driver cancelForReplacement:reply error:error]; return; }
        driver.restartReply = reply;
        TSWarmStagedUpdate(driver.item.versionString);
        if (driver.quitReply) {
            driver.verifiedRestart = YES;
            TSGuardRequested = YES;
            TSSend(5, driver.item.versionString);
            return;
        }
        TSSend(5, driver.item.versionString);
        if (driver.restartRequested || TSRestartWhenReady) {
            TSRestartWhenReady = NO;
            [driver requestRestart]; return;
        }
        [driver presentReady:^(SPUUserUpdateChoice choice) {
            if (choice == SPUUserUpdateChoiceInstall) {
                [driver requestRestart];
                return;
            }
            // Sparkle already observes application termination at Ready.
            // Sending Dismiss would end the session and lose the ability to Skip.
            if (!driver.restartReply) return;
            TSInstallOnQuitArmed = YES;
            if (TSQuitWhenReady) {
                TSQuitWhenReady = NO;
                dispatch_async(dispatch_get_main_queue(), ^{ [NSApp terminate:nil]; });
            }
        }];
    });
    [self watchVerification:generation];
}
- (void)presentReady:(void (^)(SPUUserUpdateChoice))reply {
    // Rust About keeps the Restart action while ordinary Quit can install.
    reply(SPUUserUpdateChoiceDismiss);
}
- (void)requestRestart {
    NSAssert(NSThread.isMainThread, @"Sparkle is main-thread only");
    if ((!self.restartReply && !self.retryTermination) || self.verifying || TSGuardRequested) return;
    self.verifying = YES;
    self.restartRequested = YES;
    self.verifiedRestart = NO;
    TSGuardRequested = NO;
    NSUInteger generation = ++self.generation;
    TSSend(4, nil);
    __weak TSUserDriver *weakSelf = self;
    TSCheckFreshness(self.item, self.foreground, ^(BOOL current, NSError *error) {
        TSUserDriver *driver = weakSelf;
        if (!driver || driver.generation != generation || TSPreparingAbandoned) return;
        driver.verifying = NO;
        driver.preparing = NO;
        if (!driver.restartReply && !driver.retryTermination) return;
        if (!current) {
            if (driver.restartReply) [driver cancelForReplacement:driver.restartReply error:error];
            else {
                if (driver.quitReply) { void (^quit)(BOOL) = driver.quitReply; driver.quitReply = nil; quit(NO); }
                TSSend(10, error.localizedDescription ?: @"The feed changed. This installation cannot restart until its freshness is verified.");
            }
            return;
        }
        driver.verifiedRestart = YES;
        TSGuardRequested = YES;
        // Rust reruns editor protection/UI persistence after the async check,
        // for both ordinary Quit and Okilum's Restart action.
        TSSend(5, driver.item.versionString);
    });
    [self watchVerification:generation];
}
- (void)watchVerification:(NSUInteger)generation {
    __weak TSUserDriver *weakSelf = self;
    // A stalled network request must not leave an apparently dead Restart
    // button. Invalidate this attempt; a late fetch cannot authorize install.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 15 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
        TSUserDriver *driver = weakSelf;
        if (!driver || driver.generation != generation || !driver.verifying) return;
        driver.generation += 1;
        driver.verifying = NO;
        driver.preparing = NO;
        driver.restartRequested = NO;
        TSRestartWhenReady = NO;
        driver.verifiedRestart = NO;
        TSGuardRequested = NO;
        if (driver.quitReply) { void (^quit)(BOOL) = driver.quitReply; driver.quitReply = nil; quit(NO); }
        TSSend(10, @"Update verification is taking too long. Check your connection, then choose Restart now again. Nothing was installed.");
    });
}
- (void)requestQuitInstall {
    NSAssert(NSThread.isMainThread, @"Sparkle is main-thread only");
    if (!TSInstallOnQuitArmed || !self.quitReply || self.verifying || TSManualCheck) return;
    self.verifying = YES;
    NSUInteger generation = ++self.generation;
    __weak TSUserDriver *weakSelf = self;
    TSCheckFreshness(self.item, self.foreground, ^(BOOL current, NSError *error) {
        TSUserDriver *driver = weakSelf;
        if (!driver || driver.generation != generation || TSPreparingAbandoned || !driver.quitReply) return;
        driver.verifying = NO;
        driver.preparing = NO;
        if (!current) {
            if (!error) {
                void (^reply)(SPUUserUpdateChoice) = driver.restartReply;
                if (reply) {
                    TSQuitWhenReady = YES;
                    [driver cancelForReplacement:reply error:nil];
                } else {
                    void (^quit)(BOOL) = driver.quitReply;
                    driver.quitReply = nil;
                    quit(NO);
                    TSSend(10, @"The feed changed. Okilum will stay open until the update is verified again.");
                }
                return;
            }
            void (^quit)(BOOL) = driver.quitReply;
            driver.quitReply = nil;
            quit(NO);
            TSSend(10, error.localizedDescription ?: @"The feed changed. Okilum will stay open until the update is verified again.");
            return;
        }
        driver.verifiedRestart = YES;
        TSGuardRequested = YES;
        TSSend(5, driver.item.versionString);
    });
    [self watchVerification:generation];
}
- (void)verifyQuit:(void (^)(BOOL))reply {
    // A refused termination after a prior explicit Restart is already an
    // authorized installation transaction. Preserve its freshness/editor guard.
    if (self.retryTermination) {
        self.quitReply = reply;
        if (!self.verifying) [self requestRestart];
        return;
    }
    if (TSInstallOnQuitArmed) {
        self.quitReply = reply;
        if (!TSGuardRequested) [self requestQuitInstall];
        return;
    }
    // No retained installer: wait for Sparkle's cancellation cycle before exit.
    TSQuitAfterCycle = reply;
    if (self.cancellation || self.restartReply) [self cancel];
}
- (void)showUpdateInstalledAndRelaunched:(BOOL)relaunched acknowledgement:(void (^)(void))acknowledgement {
    [self dismissUpdateInstallation];
    if (relaunched) TSSend(8, nil);
    acknowledgement();
}
- (void)dismissUpdateInstallation {
    NSAssert(NSThread.isMainThread, @"Sparkle is main-thread only");
    TSEndWarmRun();
    TSClearAdmission();
    self.cancellation = nil;
    self.retryTermination = nil;
    TSTermination.verifiedQuit = NO;
    TSInstallRequested = NO;
    self.generation += 1;
    self.preparing = NO;
    self.verifying = NO;
    if (self.quitReply) { void (^quit)(BOOL) = self.quitReply; self.quitReply = nil; quit(NO); }
    self.restartReply = nil;
    self.verifiedRestart = NO;
    self.restartRequested = NO;
    TSGuardRequested = NO;
    TSInstallOnQuitArmed = NO;
    TSQuittingForInstall = NO;
    [super dismissUpdateInstallation];
}
@end
// Sparkle's prepared installer observes termination. Gate ordinary Quit on
// freshness and editor protection, or wait for cancellation before quitting.
// Forward every other delegate callback unchanged; no GPUI/source patch.
@implementation TSTerminationDelegate
- (BOOL)respondsToSelector:(SEL)selector {
    return [super respondsToSelector:selector] || [self.original respondsToSelector:selector];
}
- (id)forwardingTargetForSelector:(SEL)selector { return self.original; }
- (void)applicationWillTerminate:(NSNotification *)notification {
    // GPUI reads its original delegate's native ivar after NSApp.run returns.
    // Restore that exact object before forwarding shutdown; never impersonate
    // or copy GPUI's private native state into this adapter.
    TSEndWarmRun();
    if (!TSQuittingForInstall) [TSDriver dismissUpdateInstallation];
    NSApp.delegate = self.original;
    if ([self.original respondsToSelector:_cmd]) [self.original applicationWillTerminate:notification];
}
- (NSApplicationTerminateReply)applicationShouldTerminate:(NSApplication *)app {
    // Repeated Quit cannot bypass helper cleanup already in progress.
    if (TSQuitAfterCycle) return NSTerminateCancel;
    if (self.verifiedQuit || (!TSDriver.restartReply && !TSDriver.retryTermination && !TSDriver.preparing && !TSCancelledCycle && !TSInstallOnQuitArmed)) {
        // Consume approval once, even if the original delegate refuses Quit.
        // Its own NSTerminateLater/reply contract remains its responsibility.
        BOOL forUpdate = self.verifiedQuit;
        self.verifiedQuit = NO;
        if (![self.original respondsToSelector:_cmd]) {
            if (forUpdate) TSTerminatingForUpdate = YES;
            return NSTerminateNow;
        }
        NSApplicationTerminateReply reply = [self.original applicationShouldTerminate:app];
        if (reply == NSTerminateCancel) TSSend(16, nil);
        else if (forUpdate) TSTerminatingForUpdate = YES;
        return reply;
    }
    [TSDriver verifyQuit:^(BOOL current) {
        if (!current) { TSSend(16, nil); return; }
        // The final Rust editor guard queues this callback outside its GPUI
        // borrow. Reissue ordinary Quit; never request Sparkle's relaunch path.
        self.verifiedQuit = YES;
        [app terminate:nil];
    }];
    return NSTerminateCancel;
}
@end
static TSUpdaterDelegate *TSDelegate;

static BOOL TSReplacingUpdate(void) { return TSDriver.replacing; }
static void TSEndReplacement(void) { TSDriver.replacing = NO; }
static BOOL TSRetainsInstallation(void) {
    return TSInstallOnQuitArmed || TSDriver.restartReply || TSDriver.retryTermination || TSDriver.preparing
        || TSDriver.verifying || TSGuardRequested;
}

static void TSStart(NSBundle *bundle, TSUserDriver *driver, TSUpdaterDelegate *delegate) {
    TSTerminatingForUpdate = NO;
    TSTermination = [TSTerminationDelegate new];
    TSTermination.original = NSApp.delegate;
    NSApp.delegate = TSTermination;
    TSProbe = [TSFreshnessProbe new];
    TSDelegate = delegate ?: [TSUpdaterDelegate new];
    TSDriver = driver;
    TSUpdater = [[SPUUpdater alloc] initWithHostBundle:bundle
                                 applicationBundle:bundle
                                        userDriver:TSDriver delegate:TSDelegate];
    // Public setting, including existing installs with an older saved value.
    // Stock Sparkle 2.10 clamps scheduling to >=1 hour. Rust also drives silent
    // metadata discovery every 28-30 minutes, without patching that minimum.
    TSUpdater.automaticallyChecksForUpdates = TSAutomaticChecks;
    TSUpdater.automaticallyDownloadsUpdates = NO; // use the guarded silent driver
    TSUpdater.updateCheckInterval = 28 * 60 + arc4random_uniform(2 * 60 + 1);
    NSError *error = nil;
    if (![TSUpdater startUpdater:&error]) TSSend(2, error.localizedDescription);
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{ TSSweepWarmRuns(); });
}
void okilum_updater_start(void) {
    // A separate Reader profile does not own this bundle's installation.
    // Sparkle's installer service is keyed by CFBundleIdentifier, not by the
    // Reader state directory: a QA copy can otherwise retain the installed
    // app's helper and cause its explicit Restart to fail (#2723).
    if (getenv("OKILUM_STATE_DIR") != NULL) return;
    TSRegisterChannelDefault();
    // A bare `cargo run` binary has no bundle feed; Sparkle would only report errors.
    if (TSUpdater || ![NSBundle.mainBundle objectForInfoDictionaryKey:@"SUFeedURL"]) return;
    TSStart(NSBundle.mainBundle, [TSUserDriver new], nil);
    [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationDidBecomeActiveNotification
        object:NSApp queue:nil usingBlock:^(NSNotification *notification) { TSSend(12, nil); }];
}

bool okilum_updater_available(void) { return TSUpdater != nil; }

void okilum_updater_set_report(TSReport report) { TSReporter = report; }
void okilum_updater_set_automatic_admission(TSAutomaticAdmission admit) { TSAdmitAutomatic = admit; }

// False while a check or download session is already running: Sparkle would
// ignore the probe and never call the delegate.
bool okilum_updater_check(bool download, bool foreground) {
    if (TSUpdater && TSPreparingAbandoned) {
        if (TSUpdater.sessionInProgress) {
            // Only an explicit foreground Retry may queue. Focus/Interval can
            // neither replace nor downgrade the user's requested download.
            if (!foreground) return false;
            TSRetryAfterCycle = YES;
            TSRetryDownload = TSRetryDownload || download;
            // The abandoned Sparkle cycle may never finish. Show plain guidance
            // immediately instead of leaving Retry visibly inert (#3708).
            TSSend(15, nil);
            return false;
        }
        TSPreparingAbandoned = NO;
    }
    // Refresh an armed download through the metadata probe. The installation
    // updater must keep its current session until Skip, Restart, or Quit.
    if (TSInstallOnQuitArmed && download && !foreground && !TSDriver.verifying
        && !TSGuardRequested && !TSQuittingForInstall && !TSProbe.completion && !TSManualCheck && !TSDriver.quitReply) {
        NSUInteger generation = TSDriver.generation;
        TSManualCheck = YES;
        dispatch_async(dispatch_get_main_queue(), ^{
            if (TSDriver.generation != generation) { TSManualCheck = NO; return; }
            TSCheckFreshness(TSDriver.item, NO, ^(BOOL current, NSError *error) {
                TSManualCheck = NO;
                if (TSDriver.generation != generation) return;
                if (!current && !error) {
                    TSQuitWhenReady = TSDriver.quitReply != nil;
                    TSDriver.foreground = NO;
                    [TSDriver cancelForReplacement:TSDriver.restartReply error:nil];
                } else if (TSDriver.quitReply) {
                    [TSDriver requestQuitInstall];
                } else {
                    TSSend(5, TSDriver.item.versionString);
                }
            });
        });
        return true;
    }
    // Sparkle's session flag describes its current driver, not ownership of our
    // retained Ready/retry continuations. Discovery must never replace them.
    if (!TSUpdater || TSInstallOnQuitArmed || TSDriver.restartReply || TSDriver.retryTermination || TSDriver.preparing
        || TSDriver.verifying || TSGuardRequested || TSUpdater.sessionInProgress || TSProbe.completion || TSManualCheck) return false;
    TSManualCheck = YES;
    dispatch_async(dispatch_get_main_queue(), ^{
        [TSProbe check:TSUpdater channels:TSChannels() foreground:NO completion:^(SUAppcastItem *selected, NSError *error) {
            TSManualCheck = NO;
            if (error && !([error.domain isEqualToString:SUSparkleErrorDomain] && error.code == SUNoUpdateError)) {
                TSEndRestartIntent(nil);
                TSSend(2, error.localizedDescription);
            }
            else if (selected) {
                TSSend(1, selected.displayVersionString);
                // A Restart chosen during this check downloads the newest update.
                if (download || TSRestartWhenReady) {
                    TSInstallRequested = YES;
                    if (foreground) [TSUpdater checkForUpdates];
                    else [TSUpdater checkForUpdatesInBackground];
                }
            }
            else { TSEndRestartIntent(TSNothingNewer); TSSend(0, nil); }
        }];
    });
    return true;
}

// Native scheduling obeys the same durable Rust preference. Sparkle's own
// automatic installer stays disabled: our silent driver stops at Ready.
void okilum_updater_set_mode(int mode) {
    TSBackgroundDownloads = mode == 0;
    TSAutomaticChecks = mode != 2;
    TSUpdater.automaticallyChecksForUpdates = TSAutomaticChecks;
    TSUpdater.automaticallyDownloadsUpdates = NO;
}
bool okilum_updater_can_cancel(void) {
    return TSInstallOnQuitArmed || TSDriver.cancellation != nil || TSDriver.restartReply != nil;
}
void okilum_updater_cancel(void) { [TSDriver cancel]; }

bool okilum_updater_install_authorized(void) {
    return TSGuardRequested || TSDriver.verifiedRestart || TSTermination.verifiedQuit;
}

static void TSAbandonPreparing(void) {
    if (!TSDriver || (!TSDriver.preparing && !TSDriver.verifying)) return;
    if (okilum_updater_install_authorized()) return;
    TSEndWarmRun();
    TSPreparingAbandoned = YES;
    // Only set TSCancelledCycle when a Ready installer is being skipped below;
    // during stuck extraction there is no installer armed on Quit, so Cmd+Q
    // must remain unblocked when the user quits to recover (#3708).
    TSInstallRequested = NO;
    TSRestartAfterCycle = NO;
    TSRestartWhenReady = NO;
    TSQuitWhenReady = NO;
    TSInstallOnQuitArmed = NO;
    TSQuittingForInstall = NO;
    TSDriver.generation += 1; // invalidate both freshness completions
    TSDriver.preparing = NO;
    TSDriver.verifying = NO;
    TSDriver.restartRequested = NO;
    TSDriver.retryTermination = nil;
    TSDriver.verifiedRestart = NO;
    TSGuardRequested = NO;
    if (TSDriver.quitReply) {
        void (^quit)(BOOL) = TSDriver.quitReply;
        TSDriver.quitReply = nil;
        quit(NO);
    }
    // Extraction offers no cancellation callback. If Ready was already
    // presented, Skip now; otherwise drop any pending Quit waiter so Cmd+Q
    // is not deadlocked if the stuck cycle never finishes (#3708).
    if (!TSDriver.restartReply && TSQuitAfterCycle) TSSend(16, nil);
    if (TSDriver.restartReply) [TSDriver cancel];
    else TSQuitAfterCycle = nil;
}

void okilum_updater_abandon_preparing(void) {
    if (NSThread.isMainThread) TSAbandonPreparing();
    else dispatch_async(dispatch_get_main_queue(), ^{ TSAbandonPreparing(); });
}

bool okilum_updater_beta(void) {
    TSRegisterChannelDefault();
    return [NSUserDefaults.standardUserDefaults boolForKey:TSBetaKey];
}

void okilum_updater_set_beta(bool enabled) {
    [NSUserDefaults.standardUserDefaults setBool:enabled forKey:TSBetaKey];
}

// Tests only: an install that never chose a channel.
void okilum_updater_forget_beta(void) {
    [NSUserDefaults.standardUserDefaults removeObjectForKey:TSBetaKey];
}

#define TS_HAS_TERMINATING_FOR_UPDATE 1
bool okilum_updater_terminating(void) {
    return TSTerminatingForUpdate;
}

void okilum_updater_set_terminating_for_test(bool terminating) {
    TSTerminatingForUpdate = terminating;
}

// Called on main only after the Rust save/recovery guards succeed.
bool okilum_updater_restart(void) {
    if (!TSUpdater || TSPreparingAbandoned) return false;
    if (!TSDriver.restartReply && !TSDriver.retryTermination) {
        // #2679: the notice the user clicked predates Sparkle's current state;
        // a newer update superseded it. Never answer «no longer ready»: keep
        // the consent and restart into the newest update once it is verified.
        TSRestartWhenReady = YES;
        TSSend(13, TSDownloadingLatest);
        // A running check, download or replacement continues by itself.
        if (TSDriver.replacing || TSDriver.preparing || TSRestartAfterCycle || TSUpdater.sessionInProgress
            || TSProbe.completion || TSManualCheck) return false;
        // Nothing is running: fetch the newest update now.
        TSInstallRequested = YES;
        [TSUpdater checkForUpdatesInBackground];
        return false;
    }
    if (TSDriver.verifying) {
        // A toast may have been drawn while initial Ready verification was
        // still running. Retain this explicit consent instead of losing it.
        TSDriver.restartRequested = YES;
        TSSend(13, @"The update is being verified. Restart will continue automatically when verification finishes.");
        return false;
    }
    if (TSGuardRequested) {
        TSSend(13, @"Restart is protecting your edits and saving the window state. It will continue automatically.");
        return false;
    }
    if (TSProbe.completion || TSManualCheck) {
        TSSend(14, @"An update check is still running. Wait for it to finish, then choose Restart now again.");
        return false;
    }
    if (!TSGuardRequested) [TSDriver requestRestart];
    return true;
}
// Separate entry point: only Rust's post-verification editor/save guards may
// consume the install continuation. Repeated UI clicks cannot bypass them.
bool okilum_updater_finish_restart(void) {
    NSCAssert(NSThread.isMainThread, @"Sparkle is main-thread only");
    BOOL armedQuit = TSInstallOnQuitArmed && TSDriver.quitReply != nil;
    BOOL installContinuation = TSDriver.restartReply || TSDriver.retryTermination || armedQuit;
    if (TSPreparingAbandoned || !installContinuation || TSDriver.verifying || !TSDriver.verifiedRestart || !TSGuardRequested) return false;
    TSDriver.preparing = NO;
    TSDriver.verifiedRestart = NO;
    TSGuardRequested = NO;
    if (TSDriver.quitReply) {
        // The same Rust protection/persistence guard has just succeeded. Only
        // now may AppKit accept ordinary Quit; do not request a relaunch.
        void (^quit)(BOOL) = TSDriver.quitReply;
        TSDriver.quitReply = nil;
        if (TSInstallOnQuitArmed) TSQuittingForInstall = YES;
        NSUInteger generation = TSDriver.generation;
        // Release GPUI's mutable App borrow before AppKit synchronously sends
        // applicationWillTerminate (the same ordering as GPUI's normal Quit).
        dispatch_async(dispatch_get_main_queue(), ^{
            if (TSDriver.generation == generation) quit(YES);
            else TSSend(16, nil);
        });
        return true;
    }
    if (TSDriver.retryTermination) {
        void (^retry)(void) = TSDriver.retryTermination;
        TSTermination.verifiedQuit = YES; // one original-delegate decision per guarded attempt
        TSSend(6, nil);
        NSUInteger generation = TSDriver.generation;
        retry(); // public Sparkle continuation, never NSApp terminate directly
        // The callback is reusable and need not be delivered again after a
        // refused quit. Keep About actionable while the application is alive.
        if (TSDriver.generation == generation && TSDriver.retryTermination) TSSend(10, nil);
        return true;
    }
    void (^continuation)(SPUUserUpdateChoice) = TSDriver.restartReply;
    TSDriver.restartReply = nil;
    // Clear retained handlers before consuming the verified continuation.
    [TSDriver dismissUpdateInstallation];
    TSTermination.verifiedQuit = YES;
    TSSend(6, nil);
    continuation(SPUUserUpdateChoiceInstall);
    return true;
}
bool okilum_updater_ready(void) {
    return !TSPreparingAbandoned && (TSInstallOnQuitArmed || TSDriver.restartReply != nil || TSDriver.retryTermination != nil);
}

// Polled on the GPUI main thread; the guard runs only after freshness succeeds.
bool okilum_updater_guard_requested(void) { return TSGuardRequested; }
// Ordinary AppKit Quit uses the same save guard but does not relaunch.
bool okilum_updater_restart_relaunches(void) { return TSDriver.quitReply == nil; }
// `reason` is what a person reads; without one only the editor guard can refuse.
void okilum_updater_refuse_restart(const char *reason) {
    TSGuardRequested = NO;
    NSString *text = reason ? [NSString stringWithUTF8String:reason] : nil;
    if (TSDriver.restartReply) {
        NSError *error = [NSError errorWithDomain:@"OkilumUpdate" code:4 userInfo:@{NSLocalizedDescriptionKey:text ?: @"Your edits could not be protected. Nothing was installed."}];
        [TSDriver cancelForReplacement:TSDriver.restartReply error:error];
    } else if (TSDriver.retryTermination) {
        TSDriver.verifiedRestart = NO;
        if (TSDriver.quitReply) { void (^quit)(BOOL) = TSDriver.quitReply; TSDriver.quitReply = nil; quit(NO); }
        TSSend(10, text ?: @"Your latest edits could not be protected. Okilum will stay open. Try Restart now again after resolving the error.");
    }
}
