/* Linux verify fixture. Delay the first metadata request for one exact path. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static void delay_metadata(const char *path) {
    const char *target = getenv("OKILUM_VERIFY_SLOW_METADATA");
    if (!target || !path || strcmp(path, target) != 0)
        return;

    const char *marker = getenv("OKILUM_VERIFY_SLOW_METADATA_MARKER");
    if (!marker)
        return;
    int fd = open(marker, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0)
        return;
    close(fd);

    struct timespec delay = {.tv_sec = 4};
    while (nanosleep(&delay, &delay) != 0 && errno == EINTR) {
    }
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
