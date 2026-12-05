/*
 * A stand-in terminal for vtebench: runs a command on a 120x40 PTY and reads
 * and throws away everything it writes, with no screen and no parsing. What
 * vtebench measures in it is the most any terminal could score on this
 * machine, so a terminal that scores the same is held back by the PTY, not
 * by itself.
 *
 *   discard [-r BYTES] [-n | -k] [-u] [-q CLASS] COMMAND...
 *
 *   -r BYTES   asks for this many bytes a read (65536)
 *   -n         never sleeps: the PTY is non-blocking and an empty one is
 *              tried again at once
 *   -k         sleeps in kevent() until the PTY is readable, then reads it
 *              dry without blocking
 *   -u         reads in the PTY's user control mode (TIOCUCNTL), where every
 *              read starts with a byte of its own, as Tern reads
 *   -q CLASS   the reader's quality of service (the command runs at the
 *              default class whatever this is)
 *
 * CLASS is one of interactive, initiated, default, utility, background.
 */
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/event.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <unistd.h>
#include <util.h>

static int qos(const char *name, qos_class_t *class) {
    static const struct { const char *name; qos_class_t class; } all[] = {
        {"interactive", QOS_CLASS_USER_INTERACTIVE},
        {"initiated", QOS_CLASS_USER_INITIATED},
        {"default", QOS_CLASS_DEFAULT},
        {"utility", QOS_CLASS_UTILITY},
        {"background", QOS_CLASS_BACKGROUND},
    };
    for (size_t i = 0; i < sizeof all / sizeof all[0]; i++) {
        if (strcmp(name, all[i].name) == 0) {
            *class = all[i].class;
            return 1;
        }
    }
    return 0;
}

static void usage(void) {
    fprintf(stderr, "usage: discard [-r BYTES] [-n | -k] [-u] [-q CLASS] COMMAND...\n");
    exit(2);
}

int main(int argc, char **argv) {
    size_t size = 65536;
    int spin = 0, queue = 0, framed = 0, own_qos = 0, opt;
    qos_class_t reader_class = QOS_CLASS_DEFAULT;
    while ((opt = getopt(argc, argv, "+r:nkuq:")) != -1) {
        switch (opt) {
        case 'r':
            size = strtoul(optarg, NULL, 10);
            if (size == 0) usage();
            break;
        case 'n':
            spin = 1;
            break;
        case 'k':
            queue = 1;
            break;
        case 'u':
            framed = 1;
            break;
        case 'q':
            if (!qos(optarg, &reader_class)) usage();
            own_qos = 1;
            break;
        default:
            usage();
        }
    }
    if (optind >= argc) usage();

    struct winsize grid = {.ws_row = 40, .ws_col = 120};
    int master;
    pid_t child = forkpty(&master, NULL, NULL, &grid);
    if (child < 0) {
        perror("forkpty");
        return 1;
    }
    if (child == 0) {
        execvp(argv[optind], argv + optind);
        _exit(127);
    }

    if (framed) {
        int on = 1;
        // TIOCUCNTL from <sys/ttycom.h>.
        if (ioctl(master, _IOW('t', 102, int), &on) != 0) {
            perror("TIOCUCNTL");
            return 1;
        }
    }
    if (own_qos) pthread_set_qos_class_self_np(reader_class, 0);
    if (spin || queue) fcntl(master, F_SETFL, fcntl(master, F_GETFL) | O_NONBLOCK);
    char *buf = malloc(size);
    if (!buf) return 1;
    int kq = -1;
    if (queue) {
        struct kevent change;
        kq = kqueue();
        EV_SET(&change, master, EVFILT_READ, EV_ADD, 0, 0, NULL);
        if (kq < 0 || kevent(kq, &change, 1, NULL, 0, NULL) < 0) {
            perror("kqueue");
            return 1;
        }
    }
    for (;;) {
        ssize_t n = read(master, buf, size);
        if (n > 0) continue;
        if (n < 0 && errno == EINTR) continue;
        if (n < 0 && errno == EAGAIN) {
            struct kevent ready;
            if (queue && kevent(kq, NULL, 0, &ready, 1, NULL) < 0 && errno != EINTR) break;
            continue;
        }
        // 0 or EIO: every holder of the other side has closed it.
        break;
    }
    int status = 0;
    waitpid(child, &status, 0);
    return WIFEXITED(status) ? WEXITSTATUS(status) : 1;
}
