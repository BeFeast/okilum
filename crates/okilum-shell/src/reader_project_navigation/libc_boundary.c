#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static void record(const char *event) {
    const char *path = getenv("OKILUM_1521_LIBC_EVENTS");
    if (!path) return;
    char line[512];
    int length = snprintf(line, sizeof line, "%s\n", event);
    if (length <= 0) return;
    if (length >= (int)sizeof line) length = sizeof line - 1;
    int fd = open(path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
    if (fd < 0) return;
    ssize_t written = write(fd, line, (size_t)length);
    (void)written;
    close(fd);
}

static void *real(void **cell, const char *name) {
    if (!*cell) *cell = dlsym(RTLD_NEXT, name);
    if (!*cell) abort();
    return *cell;
}

int connect(int fd, const struct sockaddr *address, socklen_t length) {
    static void *cell;
    char event[400] = "connect unknown";
    char host[INET6_ADDRSTRLEN] = "";
    if (address && length >= sizeof(sa_family_t)) {
        if (address->sa_family == AF_INET) {
            const struct sockaddr_in *ip = (const void *)address;
            inet_ntop(AF_INET, &ip->sin_addr, host, sizeof host);
            snprintf(event, sizeof event, "connect %s:%u", host, ntohs(ip->sin_port));
        } else if (address->sa_family == AF_INET6) {
            const struct sockaddr_in6 *ip = (const void *)address;
            inet_ntop(AF_INET6, &ip->sin6_addr, host, sizeof host);
            snprintf(event, sizeof event, "connect [%s]:%u", host, ntohs(ip->sin6_port));
        } else if (address->sa_family == AF_UNIX) {
            const struct sockaddr_un *unix_address = (const void *)address;
            snprintf(event, sizeof event, "connect unix:%.300s", unix_address->sun_path);
        } else {
            snprintf(event, sizeof event, "connect family %d", address->sa_family);
        }
    }
    record(event);
    int (*forward)(int, const struct sockaddr *, socklen_t) = real(&cell, "connect");
    return forward(fd, address, length);
}

int getaddrinfo(const char *node, const char *service, const struct addrinfo *hints,
                struct addrinfo **result) {
    static void *cell;
    char event[400];
    snprintf(event, sizeof event, "getaddrinfo %.300s", node ? node : "");
    record(event);
    int (*forward)(const char *, const char *, const struct addrinfo *, struct addrinfo **) =
        real(&cell, "getaddrinfo");
    return forward(node, service, hints, result);
}

typedef int (*spawn_fn)(pid_t *, const char *, const posix_spawn_file_actions_t *,
                        const posix_spawnattr_t *, char *const[], char *const[]);

int posix_spawn(pid_t *pid, const char *path, const posix_spawn_file_actions_t *actions,
                const posix_spawnattr_t *attributes, char *const argv[], char *const envp[]) {
    static void *cell;
    char event[400];
    snprintf(event, sizeof event, "posix_spawn %.300s", path);
    record(event);
    spawn_fn forward = real(&cell, "posix_spawn");
    return forward(pid, path, actions, attributes, argv, envp);
}

int posix_spawnp(pid_t *pid, const char *file, const posix_spawn_file_actions_t *actions,
                 const posix_spawnattr_t *attributes, char *const argv[], char *const envp[]) {
    static void *cell;
    char event[400];
    snprintf(event, sizeof event, "posix_spawnp %.300s", file);
    record(event);
    spawn_fn forward = real(&cell, "posix_spawnp");
    return forward(pid, file, actions, attributes, argv, envp);
}

/* std Command forks when it cannot use posix_spawn (uid, pre_exec);
   recorded before the fork. */
pid_t fork(void) {
    static void *cell;
    record("fork");
    pid_t (*forward)(void) = real(&cell, "fork");
    return forward();
}
