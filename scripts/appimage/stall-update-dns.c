/* Native acceptance only. Simulate an unresponsive system DNS resolver. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <netdb.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int getaddrinfo(const char *host, const char *service, const struct addrinfo *hints,
                struct addrinfo **addresses) {
    const char *marker = getenv("OKILUM_VERIFY_DNS_MARKER");
    if (marker && host && strcmp(host, "updates.befeast.com") == 0) {
        int fd = open(marker, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
        if (fd >= 0) {
            (void)write(fd, "lookup\n", 7);
            close(fd);
        }
        sleep(40);
        return EAI_AGAIN;
    }
    int (*resolve)(const char *, const char *, const struct addrinfo *,
                   struct addrinfo **) = dlsym(RTLD_NEXT, "getaddrinfo");
    return resolve(host, service, hints, addresses);
}
