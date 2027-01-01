// SPDX-License-Identifier: GPL-3.0-or-later
// Give OTBR a container-private UART, then hand PID 1 back to the image.
#define _GNU_SOURCE
#include <errno.h>
#include <pty.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static void fail(const char *what)
{
    perror(what);
    _exit(127);
}

int main(int argc, char **argv)
{
    struct stat info;
    if (getpid() != 1 || argc < 2 || stat("/run/.containerenv", &info) != 0)
        return 2;
    if (lstat("/dev/slzb07", &info) == 0 || errno != ENOENT)
        return 2;
    const char *radio = getenv("QA_RADIO");
    if (!radio || (strcmp(radio, "1") && strcmp(radio, "3")))
        return 2;

    int master, slave;
    char link[128];
    if (openpty(&master, &slave, link, NULL, NULL) != 0)
        fail("openpty");
    if (symlink(link, "/dev/slzb07") != 0)
        fail("symlink");

    pid_t child = fork();
    if (child < 0)
        fail("fork");
    if (child == 0) {
        // Keep the slave open so the simulator won't see a hangup before OTBR starts.
        if (dup2(master, STDIN_FILENO) < 0 || dup2(master, STDOUT_FILENO) < 0)
            fail("dup2");
        close(master);
        execl("/qa/ot-rcp", "ot-rcp", "-L", "127.0.0.1", radio, NULL);
        fail("ot-rcp");
    }
    close(master);
    close(slave);
    execv(argv[1], &argv[1]);
    fail("entrypoint");
}
