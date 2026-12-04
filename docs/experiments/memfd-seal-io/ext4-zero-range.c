// SPDX-License-Identifier: Apache-2.0
// See LICENSES for license details.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/statfs.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    char path[512];
    unsigned char data[5120];
    struct statfs fs;
    const char *dir = argc > 1 ? argv[1] : "/tmp";
    int path_length = snprintf(path, sizeof(path), "%s/xbl-zero-range-XXXXXX", dir);
    if (path_length < 0 || (size_t)path_length >= sizeof(path))
        return 2;
    int fd = mkstemp(path);
    if (fd < 0) {
        perror("mkstemp");
        return 2;
    }
    memset(data, 0x5a, 4096);
    if (fstatfs(fd, &fs) < 0 || write(fd, data, 4096) != 4096) {
        perror("prepare file");
        close(fd);
        unlink(path);
        return 2;
    }

    errno = 0;
    int rc = fallocate(fd, FALLOC_FL_ZERO_RANGE, 1024, 4096);
    int error = errno;
    ssize_t size = lseek(fd, 0, SEEK_END);
    ssize_t copied = pread(fd, data, sizeof(data), 0);
    bool prefix = copied >= 1024;
    bool zeros = copied == (ssize_t)sizeof(data);
    for (size_t i = 0; prefix && i < 1024; ++i)
        prefix = data[i] == 0x5a;
    for (size_t i = 1024; zeros && i < sizeof(data); ++i)
        zeros = data[i] == 0;
    close(fd);
    unlink(path);

    bool pass = fs.f_type == 0xef53 && rc == 0 && size == (ssize_t)sizeof(data) && prefix && zeros;
    printf("{\"case\":\"ext4_zero_range\",\"status\":\"%s\","
           "\"fs_magic\":\"%lx\",\"rc\":%d,\"errno\":%d,\"size\":%zd,"
           "\"preserved_prefix\":%s,\"zeroed_range\":%s}\n",
           pass ? "pass" : "fail", (unsigned long)fs.f_type, rc, error, size,
           prefix ? "true" : "false", zeros ? "true" : "false");
    return pass ? 0 : 1;
}
