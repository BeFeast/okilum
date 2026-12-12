#import <AppKit/AppKit.h>
#include <os/signpost.h>
#include <stdio.h>

typedef void (*OkilumFolderOpen)(const char *url);
static OkilumFolderOpen folderOpen;
static OkilumFolderOpen singleFileOpen;

static NSURL *singleLocalUrl(NSPasteboard *board) {
    // Finder's legacy filename list and modern file URLs are both supported.
    NSArray<NSURL *> *urls = [board readObjectsForClasses:@[NSURL.class] options:@{}];
    // A legacy filename representation may omit remote items from a mixed
    // modern selection; count the complete URL selection before consulting it.
    if (urls.count > 1) {
        return nil;
    }
    id paths = [board propertyListForType:@"NSFilenamesPboardType"];
    if (paths != nil) {
        if (![paths isKindOfClass:NSArray.class] || [paths count] != 1) {
            return nil;
        }
        id path = [paths firstObject];
        if (![path isKindOfClass:NSString.class] || ![path isAbsolutePath]) {
            return nil;
        }
        return [NSURL fileURLWithPath:path];
    }
    return urls.count == 1 ? urls.firstObject : nil;
}

@interface OkilumFolderService : NSObject
- (void)openFolderAsVault:(NSPasteboard *)board userData:(NSString *)data error:(NSString **)error;
- (void)openFileAsSingleFile:(NSPasteboard *)board userData:(NSString *)data error:(NSString **)error;
@end

@implementation OkilumFolderService
- (void)openFolderAsVault:(NSPasteboard *)board userData:(NSString *)data error:(NSString **)error {
    NSURL *url = singleLocalUrl(board);
    if (!url) {
        if (error) *error = @"Select exactly one local folder.";
        return;
    }
    NSNumber *directory = nil;
    if (!url.isFileURL || ![url getResourceValue:&directory forKey:NSURLIsDirectoryKey error:NULL]
        || !directory.boolValue) {
        if (error) *error = @"Select exactly one accessible local folder.";
        return;
    }
    if (!folderOpen) {
        if (error) *error = @"Okilum is not ready to open the folder.";
        return;
    }
    // The running app queues this URL for its open dispatcher.
    folderOpen(url.absoluteString.UTF8String);
    [NSApp activateIgnoringOtherApps:YES];
}

- (void)openFileAsSingleFile:(NSPasteboard *)board userData:(NSString *)data error:(NSString **)error {
    NSURL *url = singleLocalUrl(board);
    if (!url) {
        if (error) *error = @"Select exactly one local file.";
        return;
    }
    NSNumber *regularFile = nil;
    NSNumber *directory = nil;
    if (!url.isFileURL
        || ![url getResourceValue:&regularFile forKey:NSURLIsRegularFileKey error:NULL]
        || !regularFile.boolValue
        || ([url getResourceValue:&directory forKey:NSURLIsDirectoryKey error:NULL] && directory.boolValue)) {
        if (error) *error = @"Select exactly one accessible local file.";
        return;
    }
    if (!singleFileOpen) {
        if (error) *error = @"Okilum is not ready to open the file.";
        return;
    }
    singleFileOpen(url.absoluteString.UTF8String);
    [NSApp activateIgnoringOtherApps:YES];
}
@end

void okilum_folder_service_install(OkilumFolderOpen vaultCallback, OkilumFolderOpen singleFileCallback) {
    folderOpen = vaultCallback;
    singleFileOpen = singleFileCallback;
    static OkilumFolderService *provider;
    if (!provider) provider = [OkilumFolderService new];
    [[NSApplication sharedApplication] setServicesProvider:provider];
}

int okilum_sprint_prewarm_appkit(void) {
    @autoreleasepool {
        os_log_t log = os_log_create("com.befeast.okilum", "startup");
        os_signpost_id_t signpost = os_signpost_id_generate(log);
        os_signpost_interval_begin(log, signpost, "AppKit prewarm");
        NSApplication *app = [NSApplication sharedApplication];
        if (![app setActivationPolicy:NSApplicationActivationPolicyProhibited]) {
            os_signpost_interval_end(log, signpost, "AppKit prewarm", "activation policy failed");
            return 1;
        }
        // Complete the same signed process's system check-in before the first
        // Reader launch, without running the event loop or opening a window.
        [app finishLaunching];
        os_signpost_interval_end(log, signpost, "AppKit prewarm");
        puts("appkit-prewarm: ok");
        return 0;
    }
}
