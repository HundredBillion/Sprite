#define _GNU_SOURCE
#include <pthread.h>
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>

int pthread_create(pthread_t *thread, const pthread_attr_t *attr,
                   void *(*entry)(void *), void *argument) {
    int (*real_create)(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
    real_create = dlsym(RTLD_NEXT, "pthread_create");
    char name[32] = {0};
    pthread_getname_np(pthread_self(), name, sizeof(name));
    size_t stack = 0;
    if (attr) pthread_attr_getstacksize(attr, &stack);
    if (getenv("SPRITE_C05_FAULT") && !strcmp(name, "sprite-term-wor") &&
        stack > 0 && stack < 400000) {
        const char *pid_path = getenv("SPRITE_C05_PID");
        for (int n = 0; n < 500 && access(pid_path, F_OK); n++) usleep(10000);
        if (access(pid_path, F_OK)) return real_create(thread, attr, entry, argument);
        int fd = open(getenv("SPRITE_C05_INJECTED"), O_WRONLY | O_CREAT | O_EXCL, 0600);
        if (fd >= 0) {
            close(fd);
            return EAGAIN;
        }
    }
    return real_create(thread, attr, entry, argument);
}
