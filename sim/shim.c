// Preloaded into an unmodified program: its clocks, sleeps, thread switches, locks between threads, sockets and random numbers
// come from the simulator, 1 thread runs at a time, and each call that changes something is a point where the simulator may
// switch threads or kill the program. Files stay real. Programs it starts run outside the simulation.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <netdb.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { HELLO, POINT, FWAIT, FWAKE, SLEEP, IO, SPAWN, SPAWNED, EXIT, JOIN, CONNECT };
struct shared { uint64_t now; int64_t budget; uint64_t epoch; uint64_t rng; uint64_t epoch_s; uint64_t full; uint64_t bad_per_million; uint64_t disk_rng; uint64_t n_bad; uint64_t signal; };
struct req { uint32_t op, tid; uint64_t a, b, c; char s[232]; };

static struct shared *S;
static int passive = 1;
static uint32_t vpid;
static char ctl_path[108], net_path[108];
static char root[128]; // the only folder that may be changed
static int log_file; // what it prints goes to a file, as a service's log
static __thread int ctl __attribute__((tls_model("initial-exec"))) = -1;
static __thread uint32_t me __attribute__((tls_model("initial-exec")));
#define FDS 4096
static unsigned char kind[FDS]; // 1 Unix socket, 2 inotify, 3 simulated network
static uint64_t rcv_ns[FDS];

#define REAL(name) ({ static __typeof__(&name) f; if (!f) f = (__typeof__(&name))dlsym(RTLD_NEXT, #name); f; })
static long raw(long n, long a, long b, long c, long d, long e, long f) {
    register long r10 __asm__("r10") = d, r8 __asm__("r8") = e, r9 __asm__("r9") = f;
    long r;
    __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9) : "rcx", "r11", "memory");
    return r;
}
static long sys(long n, long a, long b, long c, long d, long e, long f) {
    long r = raw(n, a, b, c, d, e, f);
    if (r < 0 && r > -4096) { errno = -r; return -1; }
    return r;
}
#define ON (!passive && ctl >= 0)

static void die(const char *why) {
    raw(SYS_write, 2, (long)why, strlen(why), 0, 0, 0);
    raw(SYS_exit_group, 99, 0, 0, 0, 0, 0);
}
static int64_t ask(uint32_t op, uint64_t a, uint64_t b, uint64_t c, const char *s) {
    int saved = errno;
    struct req q = {op, me, a, b, c, {0}};
    if (s) strncpy(q.s, s, sizeof q.s - 1);
    long r;
    do r = raw(SYS_write, ctl, (long)&q, sizeof q, 0, 0, 0); while (r == -EINTR);
    if (r != sizeof q) die("simrun: the simulator is gone\n");
    int64_t answer;
    do r = raw(SYS_read, ctl, (long)&answer, 8, 0, 0, 0); while (r == -EINTR);
    if (r != 8) die("simrun: the simulator is gone\n");
    if (S->signal) {
        // A signal of the world arrives here, at a place that the seed chose.
        int sig = S->signal;
        S->signal = 0;
        raw(SYS_tgkill, raw(SYS_getpid, 0, 0, 0, 0, 0, 0), raw(SYS_gettid, 0, 0, 0, 0, 0, 0), sig, 0, 0, 0);
    }
    errno = saved;
    return answer;
}
static void hello(uint32_t tid) {
    int fd = raw(SYS_socket, AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, 0, 0, 0);
    struct sockaddr_un at = {AF_UNIX, {0}};
    strcpy(at.sun_path, ctl_path);
    if (raw(SYS_connect, fd, (long)&at, sizeof at, 0, 0, 0) < 0) die("simrun: no simulator\n");
    int high = raw(SYS_fcntl, fd, F_DUPFD_CLOEXEC, 700, 0, 0, 0);
    if (high < 0) die("simrun: no file number\n");
    raw(SYS_close, fd, 0, 0, 0, 0, 0);
    ctl = high;
    me = tid;
    ask(HELLO, raw(SYS_getpid, 0, 0, 0, 0, 0, 0), raw(SYS_gettid, 0, 0, 0, 0, 0, 0), 0, NULL);
}
static void note(const char *what, const char *which) {
    char line[400];
    int n = snprintf(line, sizeof line, "simrun: refused %s %s\n", what, which);
    raw(SYS_write, 2, (long)line, n < (int)sizeof line ? n : (int)sizeof line, 0, 0, 0);
}
// Nothing real may be changed: refuse a path outside the folder of this run. Relative paths are refused unless the current folder is inside.
static int foreign(const char *what, const char *p) {
    if (!S || !strncmp(p, "/dev/", 5)) return 0;
    char cwd[256] = "";
    if (*p != '/') { if (raw(SYS_getcwd, (long)cwd, sizeof cwd, 0, 0, 0, 0) <= 0) cwd[0] = 0; }
    const char *at = *p == '/' ? p : cwd;
    size_t n = strlen(root);
    if (!strncmp(at, root, n) && (at[n] == '/' || !at[n]) && !strstr(p, "/../") && strncmp(p, "../", 3)) return 0;
    note(what, p);
    errno = EACCES;
    return 1;
}
// A call that changes something is about to happen.
static void point(const char *what, uint64_t cost_ns) {
    if (!ON) return;
    S->now += cost_ns;
    if (--S->budget <= 0) ask(POINT, 0, 0, 0, what);
}
static void moved(void) { if (!passive) S->epoch++; }

__attribute__((constructor)) static void start(void) {
    const char *dir = getenv("SIMRUN_DIR"), *pid = getenv("SIMRUN_PID");
    if (!dir || !pid) return;
    vpid = atoi(pid);
    log_file = getenv("SIMRUN_LOG_FILE") != NULL;
    snprintf(root, sizeof root, "%s", dir);
    snprintf(ctl_path, sizeof ctl_path, "%s/ctl", dir);
    snprintf(net_path, sizeof net_path, "%s/net", dir);
    char path[128];
    snprintf(path, sizeof path, "%s/shared", dir);
    int fd = raw(SYS_open, (long)path, O_RDWR | O_CLOEXEC, 0, 0, 0, 0);
    if (fd < 0) die("simrun: no shared page\n");
    S = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    raw(SYS_close, fd, 0, 0, 0, 0, 0);
    hello(0);
    unsigned char *seeded = (void *)getauxval(AT_RANDOM);
    if (seeded) memset(seeded, 7, 16);
    passive = 0;
}

// ---- time
static void put(struct timespec *t, uint64_t ns) { t->tv_sec = ns / 1000000000; t->tv_nsec = ns % 1000000000; }
static uint64_t ns_of(const struct timespec *t) { return t->tv_sec * 1000000000ull + t->tv_nsec; }
static uint64_t wall(void) { return S->epoch_s * 1000000000ull + S->now; }
static int is_wall(clockid_t c) { return c == CLOCK_REALTIME || c == CLOCK_REALTIME_COARSE || c == CLOCK_TAI; }
int clock_gettime(clockid_t c, struct timespec *t) {
    if (!S) return sys(SYS_clock_gettime, c, (long)t, 0, 0, 0, 0);
    if (!passive) S->now += 200;
    put(t, is_wall(c) ? wall() : S->now);
    return 0;
}
int gettimeofday(struct timeval *t, void *z) {
    struct timespec s;
    clock_gettime(CLOCK_REALTIME, &s);
    t->tv_sec = s.tv_sec;
    t->tv_usec = s.tv_nsec / 1000;
    return 0;
}
time_t time(time_t *out) {
    struct timespec s;
    clock_gettime(CLOCK_REALTIME, &s);
    if (out) *out = s.tv_sec;
    return s.tv_sec;
}
int clock_nanosleep(clockid_t c, int flags, const struct timespec *t, struct timespec *left) {
    if (!ON) return -raw(SYS_clock_nanosleep, c, flags, (long)t, (long)left, 0, 0);
    uint64_t at = ns_of(t);
    if (!(flags & TIMER_ABSTIME)) at += S->now;
    else if (is_wall(c)) at -= S->epoch_s * 1000000000ull;
    ask(SLEEP, at, 0, 0, NULL);
    return 0;
}
int nanosleep(const struct timespec *t, struct timespec *left) {
    int e = clock_nanosleep(CLOCK_MONOTONIC, 0, t, left);
    if (e) { errno = e; return -1; }
    return 0;
}
int usleep(useconds_t us) {
    struct timespec t = {us / 1000000, us % 1000000 * 1000};
    return nanosleep(&t, NULL);
}
unsigned sleep(unsigned s) {
    struct timespec t = {s, 0};
    nanosleep(&t, NULL);
    return 0;
}
// Repeated tries wait longer each time, up to 1 ms.
static __thread uint64_t patience, tried_at;
static void retry_later(void) {
    patience = S->now - tried_at > 10 * patience + 10000 ? 1000 : patience < 500000 ? patience * 2 : 1000000;
    ask(SLEEP, S->now + patience, 0, 0, NULL);
    tried_at = S->now;
}
int sched_yield(void) {
    if (ON) retry_later();
    return 0;
}

// ---- threads
long syscall(long n, ...) {
    va_list l;
    va_start(l, n);
    long a = va_arg(l, long), b = va_arg(l, long), c = va_arg(l, long), d = va_arg(l, long), e = va_arg(l, long), f = va_arg(l, long);
    va_end(l);
    if (!ON) return sys(n, a, b, c, d, e, f);
    if (n == SYS_futex) {
        int op = b & FUTEX_CMD_MASK;
        if (op == FUTEX_WAIT || op == FUTEX_WAIT_BITSET) {
            if (__atomic_load_n((uint32_t *)a, __ATOMIC_SEQ_CST) != (uint32_t)c) { errno = EAGAIN; return -1; }
            uint64_t at = 0;
            if (d) {
                at = ns_of((struct timespec *)d);
                if (op == FUTEX_WAIT) at += S->now;
                else if (b & FUTEX_CLOCK_REALTIME) at -= S->epoch_s * 1000000000ull;
                if (!at) at = 1;
            }
            if (ask(FWAIT, a, at, 0, NULL)) { errno = ETIMEDOUT; return -1; }
            return 0;
        }
        if (op == FUTEX_WAKE || op == FUTEX_WAKE_BITSET) return ask(FWAKE, a, (uint32_t)c, 0, NULL);
    }
    if (n == SYS_getrandom) return getrandom((void *)a, b, c);
    if (n == SYS_clock_gettime) return clock_gettime(a, (void *)b);
    if (n == SYS_gettid) return vpid * 100 + me;
    return sys(n, a, b, c, d, e, f);
}
struct begin { void *(*f)(void *); void *arg; uint32_t tid; };
static void *begin(void *p) {
    struct begin b = *(struct begin *)p;
    hello(b.tid);
    free(p); // in its own turn
    void *r = b.f(b.arg);
    struct req q = {EXIT, me, 0, 0, 0, {0}};
    raw(SYS_write, ctl, (long)&q, sizeof q, 0, 0, 0);
    raw(SYS_close, ctl, 0, 0, 0, 0, 0);
    ctl = -1;
    return r;
}
#define JOINS 65536
static struct { pthread_t t; uint32_t tid; } joins[JOINS];
static int n_joins;
int pthread_create(pthread_t *t, const pthread_attr_t *attr, void *(*f)(void *), void *arg) {
    if (!ON) return REAL(pthread_create)(t, attr, f, arg);
    struct begin *b = malloc(sizeof *b);
    *b = (struct begin){f, arg, ask(SPAWN, 0, 0, 0, NULL)};
    uint32_t tid = b->tid;
    int r = REAL(pthread_create)(t, attr, begin, b);
    if (r) die("simrun: pthread_create failed\n");
    if (n_joins == JOINS) die("simrun: too many threads\n");
    joins[n_joins].t = *t;
    joins[n_joins++].tid = tid;
    ask(SPAWNED, tid, 0, 0, NULL);
    return 0;
}
int pthread_join(pthread_t t, void **out) {
    if (ON)
        for (int i = n_joins; i-- > 0;)
            if (joins[i].t == t) { ask(JOIN, joins[i].tid, 0, 0, NULL); break; }
    return REAL(pthread_join)(t, out);
}
// A lock held by a thread that waits for its turn: try again after the others ran.
#define LOCK(name, try, type) int name(type *m) { \
    if (!ON) return REAL(name)(m); \
    int r; \
    while ((r = try(m)) == EBUSY) retry_later(); \
    return r; }
LOCK(pthread_mutex_lock, pthread_mutex_trylock, pthread_mutex_t)
LOCK(pthread_rwlock_rdlock, pthread_rwlock_tryrdlock, pthread_rwlock_t)
LOCK(pthread_rwlock_wrlock, pthread_rwlock_trywrlock, pthread_rwlock_t)

// ---- identity and chance
pid_t getpid(void) { return S && !passive ? (pid_t)vpid : (pid_t)raw(SYS_getpid, 0, 0, 0, 0, 0, 0); }
pid_t gettid(void) { return S && !passive ? (pid_t)(vpid * 100 + me) : (pid_t)raw(SYS_gettid, 0, 0, 0, 0, 0, 0); }
static uint64_t chance(void) {
    uint64_t z = S->rng += 0x9e3779b97f4a7c15ull;
    z = (z ^ z >> 30) * 0xbf58476d1ce4e5b9ull;
    z = (z ^ z >> 27) * 0x94d049bb133111ebull;
    return z ^ z >> 31;
}
ssize_t getrandom(void *p, size_t n, unsigned flags) {
    if (!S || passive) return sys(SYS_getrandom, (long)p, n, flags, 0, 0, 0);
    for (size_t i = 0; i < n; i++) ((unsigned char *)p)[i] = chance();
    return n;
}

// ---- files: real, with simulated times of change, to 4 ms as in Linux
static void stamp(int fd) {
    if (!S || passive) return;
    struct timespec t[2];
    put(&t[0], wall() / 4000000 * 4000000);
    t[1] = t[0];
    raw(SYS_utimensat, fd, 0, (long)t, 0, 0, 0);
}
// Whether the disk refuses this write of `*n` bytes, or takes only a part of it.
static int disk_fails(int fd, size_t *n) {
    if (!S || passive || !(S->full | S->bad_per_million) || (fd <= 2 && !log_file)) return 0;
    struct stat s;
    if (raw(SYS_fstat, fd, (long)&s, 0, 0, 0, 0) || !S_ISREG(s.st_mode)) return 0;
    S->disk_rng = S->disk_rng * 6364136223846793005ull + 1442695040888963407ull;
    uint64_t dice = S->disk_rng >> 33;
    if (S->full) {
        S->n_bad++;
        if (*n > 1 && dice % 8 == 0) { *n = 1 + dice / 8 % (*n - 1); return 0; }
        errno = ENOSPC;
        return 1;
    }
    if (fd <= 2 || dice % 1000000 >= S->bad_per_million) return 0;
    S->n_bad++;
    errno = EIO;
    return 1;
}
// A new file or name needs space too.
static int no_room(void) {
    if (!S || passive || !S->full) return 0;
    S->n_bad++;
    errno = ENOSPC;
    return 1;
}
static int opened(int fd, int flags) {
    if (fd >= 0 && fd < FDS) {
        kind[fd] = 0;
        if (flags & (O_CREAT | O_TRUNC)) {
            struct stat s;
            if (!raw(SYS_fstat, fd, (long)&s, 0, 0, 0, 0) && S_ISREG(s.st_mode) && !s.st_size) stamp(fd);
            moved();
        }
    }
    return fd;
}
#define MODE int mode = 0; if (flags & (O_CREAT | __O_TMPFILE)) { va_list l; va_start(l, flags); mode = va_arg(l, int); va_end(l); }
#define OPEN_POINT if ((flags & (O_CREAT | O_TRUNC | O_WRONLY | O_RDWR)) && foreign("open", p)) return -1; if (flags & (O_CREAT | O_TRUNC)) { point("open", 3000); if ((flags & O_CREAT) && S && S->full && raw(SYS_access, (long)p, 0, 0, 0, 0, 0) && no_room()) return -1; }
int open(const char *p, int flags, ...) { MODE OPEN_POINT; return opened(sys(SYS_open, (long)p, flags, mode, 0, 0, 0), flags); }
int open64(const char *p, int flags, ...) { MODE OPEN_POINT; return opened(sys(SYS_open, (long)p, flags, mode, 0, 0, 0), flags); }
int openat(int d, const char *p, int flags, ...) { MODE OPEN_POINT; return opened(sys(SYS_openat, d, (long)p, flags, mode, 0, 0), flags); }
int openat64(int d, const char *p, int flags, ...) { MODE OPEN_POINT; return opened(sys(SYS_openat, d, (long)p, flags, mode, 0, 0), flags); }
#define PATH_CHANGE(name, args, p1, p2, nr, ...) int name args { if (foreign(#name, p1) || foreign(#name, p2)) return -1; point(#name, 5000); int r = sys(nr, __VA_ARGS__); moved(); return r; }
#define CHANGE(ret, name, args, nr, cost, ...) ret name args { point(#name, cost); ret r = sys(nr, __VA_ARGS__); moved(); return r; }
PATH_CHANGE(rename, (const char *a, const char *b), a, b, SYS_rename, (long)a, (long)b, 0, 0, 0, 0)
PATH_CHANGE(unlink, (const char *a), a, a, SYS_unlink, (long)a, 0, 0, 0, 0, 0)
PATH_CHANGE(unlinkat, (int d, const char *a, int f), (d == AT_FDCWD ? a : root), root, SYS_unlinkat, d, (long)a, f, 0, 0, 0)
int mkdir(const char *a, mode_t m) { if (foreign("mkdir", a)) return -1; point("mkdir", 5000); if (no_room()) return -1; int r = sys(SYS_mkdir, (long)a, m, 0, 0, 0, 0); moved(); return r; }
PATH_CHANGE(symlink, (const char *a, const char *b), b, b, SYS_symlink, (long)a, (long)b, 0, 0, 0, 0)
PATH_CHANGE(linkat, (int d, const char *a, int e, const char *b, int f), a, b, SYS_linkat, d, (long)a, e, (long)b, f, 0)
int fsync(int fd) { point("fsync", 1000000); size_t n = 1; if (S && !S->full && disk_fails(fd, &n)) return -1; int r = sys(SYS_fsync, fd, 0, 0, 0, 0, 0); moved(); return r; }
int fdatasync(int fd) { point("fdatasync", 1000000); size_t n = 1; if (S && !S->full && disk_fails(fd, &n)) return -1; int r = sys(SYS_fdatasync, fd, 0, 0, 0, 0, 0); moved(); return r; }
#define STAMPED(ret, name, args, nr, ...) ret name args { point(#name, 3000); ret r = sys(nr, __VA_ARGS__); if (r >= 0) stamp(fd); moved(); return r; }
ssize_t pwrite (int fd, const void *p, size_t n, off_t at) { point("pwrite", 3000); if (disk_fails(fd, &n)) return -1; ssize_t r = sys(SYS_pwrite64, fd, (long)p, n, at, 0, 0); if (r >= 0) stamp(fd); moved(); return r; }
ssize_t pwrite64 (int fd, const void *p, size_t n, off64_t at) { point("pwrite64", 3000); if (disk_fails(fd, &n)) return -1; ssize_t r = sys(SYS_pwrite64, fd, (long)p, n, at, 0, 0); if (r >= 0) stamp(fd); moved(); return r; }
STAMPED(int, ftruncate, (int fd, off_t n), SYS_ftruncate, fd, n, 0, 0, 0, 0)
STAMPED(int, ftruncate64, (int fd, off64_t n), SYS_ftruncate, fd, n, 0, 0, 0, 0)
// `copy_file_range` and `sendfile` below succeed on a full disk.
STAMPED(ssize_t, copy_file_range, (int in, off64_t *a, int fd, off64_t *b, size_t n, unsigned f), SYS_copy_file_range, in, (long)a, fd, (long)b, n, f)
STAMPED(ssize_t, sendfile64, (int fd, int in, off64_t *at, size_t n), SYS_sendfile, fd, in, (long)at, n, 0, 0)

// ---- waiting for files, locks and sockets
#define KIND(fd) ((fd) >= 0 && (fd) < FDS ? kind[fd] : 0)
static int io_wait(uint64_t at) { return ask(IO, at, 0, 0, NULL) == 0; } // false when the time is over
int poll(struct pollfd *p, nfds_t n, int ms) {
    int managed = 0;
    for (nfds_t i = 0; i < n; i++) managed |= KIND(p[i].fd);
    if (!ON || !managed) return sys(SYS_poll, (long)p, n, ms, 0, 0, 0);
    uint64_t at = ms < 0 ? 0 : S->now + ms * 1000000ull + 1;
    for (;;) {
        int r = sys(SYS_poll, (long)p, n, 0, 0, 0, 0);
        if (r || !ms) return r;
        if (!io_wait(at)) return 0;
    }
}
static int blocking(int fd) { return !(raw(SYS_fcntl, fd, F_GETFL, 0, 0, 0, 0) & O_NONBLOCK); }
// Whether to try again after a call that would have blocked.
static int again(int fd, int flags, uint64_t *at) {
    if (errno != EAGAIN || !ON || (flags & MSG_DONTWAIT) || !blocking(fd)) return 0;
    if (!*at && rcv_ns[fd]) *at = S->now + rcv_ns[fd];
    if (io_wait(*at)) return 1;
    errno = EAGAIN;
    return 0;
}
ssize_t recvfrom(int fd, void *p, size_t n, int flags, struct sockaddr *a, socklen_t *l) {
    if (!ON || !KIND(fd)) return sys(SYS_recvfrom, fd, (long)p, n, flags, (long)a, (long)l);
    uint64_t at = 0;
    ssize_t r;
    do r = sys(SYS_recvfrom, fd, (long)p, n, flags | MSG_DONTWAIT, (long)a, (long)l); while (r < 0 && again(fd, flags, &at));
    return r;
}
ssize_t recv(int fd, void *p, size_t n, int flags) { return recvfrom(fd, p, n, flags, NULL, NULL); }
ssize_t recvmsg(int fd, struct msghdr *m, int flags) {
    if (!ON || !KIND(fd)) return sys(SYS_recvmsg, fd, (long)m, flags, 0, 0, 0);
    uint64_t at = 0;
    ssize_t r;
    do r = sys(SYS_recvmsg, fd, (long)m, flags | MSG_DONTWAIT, 0, 0, 0); while (r < 0 && again(fd, flags, &at));
    return r;
}
ssize_t read(int fd, void *p, size_t n) {
    if (ON && (KIND(fd) & 1)) return recvfrom(fd, p, n, 0, NULL, NULL);
    if (ON && KIND(fd) == 2) {
        struct pollfd w = {fd, POLLIN, 0};
        if (blocking(fd)) poll(&w, 1, -1);
    }
    return sys(SYS_read, fd, (long)p, n, 0, 0, 0);
}
ssize_t sendmsg(int fd, const struct msghdr *m, int flags) {
    if (!ON || !KIND(fd)) return sys(SYS_sendmsg, fd, (long)m, flags, 0, 0, 0);
    point("send", 5000);
    uint64_t at = 0;
    ssize_t r;
    do r = sys(SYS_sendmsg, fd, (long)m, flags | MSG_DONTWAIT | MSG_NOSIGNAL, 0, 0, 0); while (r < 0 && again(fd, flags, &at));
    moved();
    return r;
}
ssize_t send(int fd, const void *p, size_t n, int flags) {
    struct iovec v = {(void *)p, n};
    struct msghdr m = {0};
    m.msg_iov = &v;
    m.msg_iovlen = 1;
    return sendmsg(fd, &m, flags);
}
ssize_t sendto(int fd, const void *p, size_t n, int flags, const struct sockaddr *a, socklen_t l) {
    return a ? sys(SYS_sendto, fd, (long)p, n, flags, (long)a, l) : send(fd, p, n, flags);
}
ssize_t write(int fd, const void *p, size_t n) {
    if (ON && (KIND(fd) & 1)) return send(fd, p, n, 0);
    if (ON && fd > 2) point("write", 3000);
    if (ON && n && disk_fails(fd, &n)) return -1;
    ssize_t r = sys(SYS_write, fd, (long)p, n, 0, 0, 0);
    if (r >= 0 && ON && fd > 2) { stamp(fd); moved(); }
    return r;
}
ssize_t writev(int fd, const struct iovec *v, int n) {
    if (ON && (KIND(fd) & 1)) {
        struct msghdr m = {0};
        m.msg_iov = (struct iovec *)v;
        m.msg_iovlen = n;
        return sendmsg(fd, &m, 0);
    }
    if (ON && fd > 2) point("writev", 3000);
    size_t all = 1;
    if (ON && disk_fails(fd, &all)) return -1;
    ssize_t r = sys(SYS_writev, fd, (long)v, n, 0, 0, 0);
    if (r >= 0 && ON && fd > 2) { stamp(fd); moved(); }
    return r;
}
int flock(int fd, int op) {
    if (!ON) return sys(SYS_flock, fd, op, 0, 0, 0, 0);
    point("flock", 2000);
    for (;;) {
        int r = sys(SYS_flock, fd, op | LOCK_NB, 0, 0, 0, 0);
        if (op & LOCK_UN) moved();
        if (!r || errno != EWOULDBLOCK || (op & LOCK_NB)) return r;
        io_wait(0);
    }
}
static int control(int fd, int cmd, long arg) {
    if (cmd == F_SETLKW && ON) {
        while (sys(SYS_fcntl, fd, F_SETLK, arg, 0, 0, 0)) {
            if (errno != EAGAIN && errno != EACCES) return -1;
            io_wait(0);
        }
        return 0;
    }
    if (cmd == F_SETLK && ON) point("lock", 1000);
    int r = sys(SYS_fcntl, fd, cmd, arg, 0, 0, 0);
    if ((cmd == F_DUPFD || cmd == F_DUPFD_CLOEXEC) && r >= 0 && r < FDS && fd < FDS) { kind[r] = kind[fd]; rcv_ns[r] = rcv_ns[fd]; }
    if (cmd == F_SETLK) moved();
    return r;
}
int fcntl(int fd, int cmd, ...) { va_list l; va_start(l, cmd); long a = va_arg(l, long); va_end(l); return control(fd, cmd, a); }
int fcntl64(int fd, int cmd, ...) { va_list l; va_start(l, cmd); long a = va_arg(l, long); va_end(l); return control(fd, cmd, a); }
int close(int fd) {
    if (fd >= 0 && fd < FDS) { kind[fd] = 0; rcv_ns[fd] = 0; }
    int r = sys(SYS_close, fd, 0, 0, 0, 0, 0);
    if (S) moved();
    return r;
}
int inotify_init1(int flags) {
    int fd = sys(SYS_inotify_init1, flags, 0, 0, 0, 0, 0);
    if (fd >= 0 && fd < FDS) kind[fd] = 2;
    return fd;
}

// ---- sockets
int socket(int domain, int type, int protocol) {
    int fd = sys(SYS_socket, domain, type, protocol, 0, 0, 0);
    if (fd >= 0 && fd < FDS) { kind[fd] = domain == AF_UNIX ? 1 : 3; rcv_ns[fd] = 0; }
    return fd;
}
int accept4(int fd, struct sockaddr *a, socklen_t *l, int flags) {
    if (!ON) return sys(SYS_accept4, fd, (long)a, (long)l, flags, 0, 0);
    if (blocking(fd)) { struct pollfd w = {fd, POLLIN, 0}; poll(&w, 1, -1); }
    int r = sys(SYS_accept4, fd, (long)a, (long)l, flags, 0, 0);
    if (r >= 0 && r < FDS) { kind[r] = 1; rcv_ns[r] = 0; }
    moved();
    return r;
}
int accept(int fd, struct sockaddr *a, socklen_t *l) { return accept4(fd, a, l, 0); }
int connect(int fd, const struct sockaddr *a, socklen_t l) {
    if (!ON) return sys(SYS_connect, fd, (long)a, l, 0, 0, 0);
    char to[232] = "";
    if (a->sa_family == AF_UNIX) {
        snprintf(to, sizeof to, "unix:%.*s", (int)(l - 2), ((struct sockaddr_un *)a)->sun_path);
    } else if (a->sa_family == AF_INET) {
        const struct sockaddr_in *in = (const void *)a;
        char host[64];
        inet_ntop(AF_INET, &in->sin_addr, host, sizeof host);
        snprintf(to, sizeof to, "tcp:%s:%d", host, ntohs(in->sin_port));
    } else {
        snprintf(to, sizeof to, "family:%d", a->sa_family);
    }
    int64_t r = ask(CONNECT, 0, 0, 0, to);
    if (r < 0) { errno = -r; return -1; }
    if (r == 0) { // another program inside the simulation
        int done = sys(SYS_connect, fd, (long)a, l, 0, 0, 0);
        moved();
        return done;
    }
    int s = raw(SYS_socket, AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, 0, 0, 0);
    struct sockaddr_un at = {AF_UNIX, {0}};
    strcpy(at.sun_path, net_path);
    if (raw(SYS_connect, s, (long)&at, sizeof at, 0, 0, 0) < 0) die("simrun: no network\n");
    raw(SYS_fcntl, s, F_SETFL, raw(SYS_fcntl, fd, F_GETFL, 0, 0, 0, 0), 0, 0, 0);
    raw(SYS_dup3, s, fd, O_CLOEXEC, 0, 0, 0);
    raw(SYS_close, s, 0, 0, 0, 0, 0);
    kind[fd] = 3;
    moved();
    return 0;
}
int setsockopt(int fd, int level, int name, const void *v, socklen_t l) {
    if (level == SOL_SOCKET && name == SO_RCVTIMEO && fd < FDS) {
        const struct timeval *t = v;
        rcv_ns[fd] = t->tv_sec * 1000000000ull + t->tv_usec * 1000ull;
    }
    if (KIND(fd) == 3 && level != SOL_SOCKET) return 0;
    return sys(SYS_setsockopt, fd, level, name, (long)v, l, 0);
}
static int fake_name(struct sockaddr *a, socklen_t *l) {
    struct sockaddr_in in = {.sin_family = AF_INET, .sin_port = htons(9), .sin_addr = {htonl(INADDR_LOOPBACK)}};
    memcpy(a, &in, *l < sizeof in ? *l : sizeof in);
    *l = sizeof in;
    return 0;
}
int getpeername(int fd, struct sockaddr *a, socklen_t *l) { return KIND(fd) == 3 ? fake_name(a, l) : sys(SYS_getpeername, fd, (long)a, (long)l, 0, 0, 0); }
int getsockname(int fd, struct sockaddr *a, socklen_t *l) { return KIND(fd) == 3 ? fake_name(a, l) : sys(SYS_getsockname, fd, (long)a, (long)l, 0, 0, 0); }
int shutdown(int fd, int how) { int r = sys(SYS_shutdown, fd, how, 0, 0, 0, 0); if (S) moved(); return r; }
int getaddrinfo(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **out) {
    struct in_addr ip;
    if (S && !passive && node && inet_pton(AF_INET, node, &ip) != 1) return EAI_NONAME; // nothing outside is reachable
    return REAL(getaddrinfo)(node, service, hints, out);
}

// ---- TLS: in the simulation the bytes go in the clear, through the program's own BIO
typedef struct ssl_st SSL;
typedef struct ssl_ctx_st SSL_CTX;
typedef struct bio_st BIO;
#define LIB(ret, name, ...) ((ret (*)(__VA_ARGS__))({ static void *f; if (!f) f = dlsym(RTLD_NEXT, #name); f; }))
static __thread int tls_error;
int SSL_connect(SSL *s) { return ON ? 1 : LIB(int, SSL_connect, SSL *)(s); }
int SSL_shutdown(SSL *s) { return ON ? 1 : LIB(int, SSL_shutdown, SSL *)(s); }
long SSL_get_verify_result(const SSL *s) { return ON ? 0 : LIB(long, SSL_get_verify_result, const SSL *)(s); }
static int tls_done(BIO *b, int n, size_t *out) {
    if (n > 0) { *out = n; tls_error = 0; return 1; }
    int retry = LIB(int, BIO_test_flags, const BIO *, int)(b, 8);
    tls_error = retry ? 2 : n == 0 ? 6 : 5; // want read, end, system call
    return 0;
}
int SSL_read_ex(SSL *s, void *p, size_t n, size_t *out) {
    if (!ON) return LIB(int, SSL_read_ex, SSL *, void *, size_t, size_t *)(s, p, n, out);
    BIO *b = LIB(BIO *, SSL_get_rbio, const SSL *)(s);
    return tls_done(b, LIB(int, BIO_read, BIO *, void *, int)(b, p, n), out);
}
int SSL_write_ex(SSL *s, const void *p, size_t n, size_t *out) {
    if (!ON) return LIB(int, SSL_write_ex, SSL *, const void *, size_t, size_t *)(s, p, n, out);
    BIO *b = LIB(BIO *, SSL_get_wbio, const SSL *)(s);
    return tls_done(b, LIB(int, BIO_write, BIO *, const void *, int)(b, p, n), out);
}
int SSL_get_error(const SSL *s, int r) { return ON ? tls_error : LIB(int, SSL_get_error, const SSL *, int)(s, r); }
int SSL_CTX_set_default_verify_paths(SSL_CTX *c) { return ON ? 1 : LIB(int, SSL_CTX_set_default_verify_paths, SSL_CTX *)(c); }
int SSL_CTX_load_verify_locations(SSL_CTX *c, const char *f, const char *d) { return ON ? 1 : LIB(int, SSL_CTX_load_verify_locations, SSL_CTX *, const char *, const char *)(c, f, d); }

// ---- other processes are out of reach
int kill(pid_t p, int sig) {
    if (!S || (!passive && p == (pid_t)vpid)) return sys(SYS_kill, S ? raw(SYS_getpid, 0, 0, 0, 0, 0, 0) : p, sig, 0, 0, 0, 0);
    if (sig) note("kill", "of another process");
    errno = ESRCH;
    return -1;
}
int killpg(pid_t p, int sig) { return kill(-p, sig); }
int setpriority(__priority_which_t w, id_t who, int n) { return 0; }

// ---- programs it starts run outside the simulation
static char **outside(char *const *env) {
    int n = 0, k = 0;
    while (env && env[n]) n++;
    char **clean = malloc((n + 1) * sizeof *clean);
    for (int i = 0; i < n; i++)
        if (strncmp(env[i], "LD_PRELOAD=", 11) && strncmp(env[i], "SIMRUN_", 7)) clean[k++] = env[i];
    clean[k] = NULL;
    return clean;
}
// Only the stand-ins in the folder `bin` of this run may be started.
static int stand_in(const char *f, char *out, size_t n) {
    const char *name = strrchr(f, '/');
    snprintf(out, n, "%s/bin/%s", root, name ? name + 1 : f);
    if (!raw(SYS_access, (long)out, X_OK, 0, 0, 0, 0)) return 1;
    note("program", f);
    return 0;
}
pid_t fork(void) {
    point("fork", 100000);
    pid_t p = REAL(fork)();
    if (!p) passive = 1;
    return p;
}
int posix_spawnp(pid_t *p, const char *f, const posix_spawn_file_actions_t *a, const posix_spawnattr_t *t, char *const v[], char *const e[]) {
    if (!S) return REAL(posix_spawnp)(p, f, a, t, v, e);
    point("spawn", 1000000);
    char path[256];
    if (!stand_in(f, path, sizeof path)) return ENOENT;
    char **clean = outside(e);
    int r = REAL(posix_spawnp)(p, path, a, t, v, clean);
    free(clean);
    return r;
}
int pidfd_spawnp(int *p, const char *f, const posix_spawn_file_actions_t *a, const posix_spawnattr_t *t, char *const v[], char *const e[]) {
    return ENOSYS; // Rust then uses posix_spawnp or fork
}
// Stand-ins run in real time and end at once: a look whether one has ended waits for its end, or a busy machine would change the run.
pid_t waitpid(pid_t p, int *status, int options) {
    struct timespec pause = {0, 100000};
    for (int i = 0; ON && options & WNOHANG && i < 100000; i++) {
        pid_t r = sys(SYS_wait4, p, (long)status, options, 0, 0, 0);
        if (r) return r;
        raw(SYS_nanosleep, (long)&pause, 0, 0, 0, 0, 0);
    }
    return sys(SYS_wait4, p, (long)status, options, 0, 0, 0);
}
extern char **environ;
int execvp(const char *f, char *const v[]) {
    char path[256];
    if (S) {
        if (!stand_in(f, path, sizeof path)) { errno = ENOENT; return -1; }
        environ = outside(environ);
        f = path;
    }
    return REAL(execvp)(f, v);
}
