/* Native acceptance only. Simulate an unresponsive system DNS resolver. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void mark_attempt(const char *marker, const char *kind) {
    if (!marker) {
        return;
    }
    int fd = open(marker, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
    if (fd >= 0) {
        (void)write(fd, kind, strlen(kind));
        close(fd);
    }
}

int getaddrinfo(const char *host, const char *service, const struct addrinfo *hints,
                struct addrinfo **addresses) {
    const char *marker = getenv("OKILUM_VERIFY_DNS_MARKER");
    if (marker && host && strcmp(host, "updates.befeast.com") == 0) {
        mark_attempt(marker, "lookup\n");
        sleep(40);
        return EAI_AGAIN;
    }
    int (*resolve)(const char *, const char *, const struct addrinfo *,
                   struct addrinfo **) = dlsym(RTLD_NEXT, "getaddrinfo");
    return resolve(host, service, hints, addresses);
}

/* Exercise Retry when both pinned DoH endpoints are unreachable. */
int connect(int fd, const struct sockaddr *address, socklen_t len) {
    if (address && len >= sizeof(struct sockaddr_in) && address->sa_family == AF_INET) {
        const struct sockaddr_in *ipv4 = (const struct sockaddr_in *)address;
        const uint32_t ip = ntohl(ipv4->sin_addr.s_addr);
        if (ntohs(ipv4->sin_port) == 443 &&
            (ip == 0x01010101 || ip == 0x08080808)) {
            mark_attempt(getenv("OKILUM_VERIFY_DNS_MARKER"), "doh\n");
            if (getenv("OKILUM_VERIFY_BLOCK_DOH")) {
                errno = ENETUNREACH;
                return -1;
            }
        }
    }
    int (*real_connect)(int, const struct sockaddr *, socklen_t) =
        dlsym(RTLD_NEXT, "connect");
    return real_connect(fd, address, len);
}
