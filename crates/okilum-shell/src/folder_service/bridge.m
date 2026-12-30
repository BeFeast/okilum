#import <AppKit/AppKit.h>
#include <mach/mach.h>
#include <os/signpost.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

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

static BOOL okilum_has_thread_named(const char *target) {
    thread_act_array_t threads = NULL;
    mach_msg_type_number_t count = 0;
    if (task_threads(mach_task_self(), &threads, &count) != KERN_SUCCESS) {
        return NO;
    }
    BOOL found = NO;
    for (mach_msg_type_number_t i = 0; i < count; i++) {
        if (!found) {
            pthread_t pt = pthread_from_mach_thread_np(threads[i]);
            char name[64] = {0};
            if (pt && pthread_getname_np(pt, name, sizeof(name)) == 0
                && strcmp(name, target) == 0) {
                found = YES;
            }
        }
        mach_port_deallocate(mach_task_self(), threads[i]);
    }
    vm_deallocate(mach_task_self(), (vm_address_t)threads, count * sizeof(thread_act_t));
    return found;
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
        // Wait for GPUI's background Metal pipeline compilation (started before
        // this call) so the per-binary Metal shader cache is warm on first launch (#3814).
        for (int attempt = 0; attempt < 400; attempt++) {
            if (!okilum_has_thread_named("gpui-metal-pipelines")) {
                break;
            }
            usleep(5000);
        }
        os_signpost_interval_end(log, signpost, "AppKit prewarm");
        puts("appkit-prewarm: ok");
        return 0;
    }
}
