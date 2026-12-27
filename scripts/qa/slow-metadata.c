/* Linux verify fixture. Delay the first matching metadata request or staging flush. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static void delay_once(const char *marker, time_t seconds) {
    if (!marker)
        return;
    int fd = open(marker, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0)
        return;
    close(fd);

    struct timespec delay = {.tv_sec = seconds};
    while (nanosleep(&delay, &delay) != 0 && errno == EINTR) {
    }
}

static void delay_saved_target(const char *path) {
    const char *target = getenv("OKILUM_VERIFY_SLOW_SAVED_TARGET");
    if (target && path && strcmp(path, target) == 0)
        delay_once(getenv("OKILUM_VERIFY_SLOW_SAVED_TARGET_MARKER"), 4);
}

static void delay_metadata(const char *path) {
    const char *target = getenv("OKILUM_VERIFY_SLOW_METADATA");
    if (target && path && strcmp(path, target) == 0)
        delay_once(getenv("OKILUM_VERIFY_SLOW_METADATA_MARKER"), 4);
    delay_saved_target(path);
}

int fsync(int fd) {
    int (*real_fsync)(int) = dlsym(RTLD_NEXT, "fsync");
    const char *prefix = getenv("OKILUM_VERIFY_SLOW_PDF_OUTPUT");
    if (prefix) {
        char descriptor[64], path[PATH_MAX];
        snprintf(descriptor, sizeof descriptor, "/proc/self/fd/%d", fd);
        ssize_t length = readlink(descriptor, path, sizeof path - 1);
        if (length >= 0) {
            path[length] = '\0';
            const char *entry = strrchr(path, '/');
            if (strncmp(path, prefix, strlen(prefix)) == 0 &&
                entry && strcmp(entry, "/file") == 0)
                delay_once(getenv("OKILUM_VERIFY_SLOW_PDF_OUTPUT_MARKER"), 8);
        }
    }
    const char *every = getenv("OKILUM_VERIFY_SLOW_FSYNC_MS");
    if (every)
        usleep(atoi(every) * 1000);
    return real_fsync(fd);
}

int statx(int dirfd, const char *path, int flags, unsigned mask, struct statx *info) {
    int (*real_statx)(int, const char *, int, unsigned, struct statx *) =
        dlsym(RTLD_NEXT, "statx");
    delay_metadata(path);
    return real_statx(dirfd, path, flags, mask, info);
}

int lstat64(const char *path, struct stat64 *info) {
    int (*real_lstat64)(const char *, struct stat64 *) = dlsym(RTLD_NEXT, "lstat64");
    delay_metadata(path);
    return real_lstat64(path, info);
}

char *realpath(const char *path, char *resolved) {
    char *(*real)(const char *, char *) = dlsym(RTLD_NEXT, "realpath");
    const char *target = getenv("OKILUM_VERIFY_SLOW_HISTORY_ROOT");
    if (target && path && strcmp(path, target) == 0)
        delay_once(getenv("OKILUM_VERIFY_SLOW_HISTORY_MARKER"), 4);
    return real(path, resolved);
}
