// SPDX-License-Identifier: Apache-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/falloc.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int failures;
static int fresh(size_t size) {
    int fd = memfd_create("xbl-seal-review", MFD_ALLOW_SEALING);
    if (fd < 0 || ftruncate(fd, (off_t)size)) exit(2);
    return fd;
}
static void seal(int fd, int flags) { if (fcntl(fd,F_ADD_SEALS,flags)) exit(2); }
static void result(const char *name, int fd, long rc, int error, long want, int want_error, long want_size) {
    struct stat st;
    if (fstat(fd,&st)) exit(2);
    int pass = rc == want && error == want_error && st.st_size == want_size;
    if (!pass) ++failures;
    printf("{\"case\":\"%s\",\"status\":\"%s\",\"rc\":%ld,\"errno\":%d,\"size\":%lld}\n",
           name,pass?"pass":"fail",rc,error,(long long)st.st_size);
}
static void short_write(long size, const char *name) {
    int fd = fresh((size_t)size); seal(fd,F_SEAL_GROW);
    char payload[8192]; memset(payload,0x5a,sizeof payload);
    errno = 0; long rc = pwrite(fd,payload,sizeof payload,0); int error = rc<0?errno:0;
    result(name,fd,rc,error,4096,0,size); close(fd);
}
static void allocation(const char *name, int seals, int mode, long want, int error, long size) {
    int fd=fresh(0);seal(fd,seals);errno=0;
    long rc=syscall(SYS_fallocate,fd,mode,0,4096);int saved=rc<0?errno:0;
    result(name,fd,rc,saved,want,error,size);close(fd);
}
static void map_capability(void) {
    int fd=fresh(4096);void *p=mmap(NULL,4096,PROT_READ,MAP_SHARED,fd,0);
    if(p==MAP_FAILED)exit(2);
    errno=0;long rc=fcntl(fd,F_ADD_SEALS,F_SEAL_WRITE);int saved=rc<0?errno:0;
    result("readonly-maywrite-blocks-seal",fd,rc,saved,-1,EBUSY,4096);
    munmap(p,4096);errno=0;rc=fcntl(fd,F_ADD_SEALS,F_SEAL_WRITE);saved=rc<0?errno:0;
    result("last-unmap-releases-capability",fd,rc,saved,0,0,4096);close(fd);

    fd=fresh(4096);p=mmap(NULL,4096,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
    if(p==MAP_FAILED||mprotect(p,4096,PROT_READ))exit(2);
    errno=0;rc=fcntl(fd,F_ADD_SEALS,F_SEAL_WRITE);saved=rc<0?errno:0;
    result("downgrade-keeps-maywrite",fd,rc,saved,-1,EBUSY,4096);
    munmap(p,4096);close(fd);

    fd=fresh(4096);p=mmap(NULL,4096,PROT_READ,MAP_SHARED,fd,0);
    if(p==MAP_FAILED)exit(2);
    seal(fd,F_SEAL_FUTURE_WRITE);
    errno=0;rc=mprotect(p,4096,PROT_READ|PROT_WRITE);saved=rc<0?errno:0;
    result("old-readonly-future-upgrade",fd,rc,saved,0,0,4096);
    if(rc==0){ ((volatile char *)p)[0]='F'; char byte=0;if(pread(fd,&byte,1,0)!=1||byte!='F')exit(3); }
    munmap(p,4096);
    p=mmap(NULL,4096,PROT_READ,MAP_SHARED,fd,0);if(p==MAP_FAILED)exit(2);
    errno=0;rc=mprotect(p,4096,PROT_READ|PROT_WRITE);saved=rc<0?errno:0;
    result("new-readonly-future-no-upgrade",fd,rc,saved,-1,EACCES,4096);munmap(p,4096);
    errno=0;p=mmap(NULL,4096,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);saved=p==MAP_FAILED?errno:0;
    result("new-writable-future-denied",fd,p==MAP_FAILED?-1:0,saved,-1,EPERM,4096);
    if(p!=MAP_FAILED)munmap(p,4096);
    close(fd);
}
static void short_copy(void) {
    int in=fresh(8192),out=fresh(4096);char payload[8192];memset(payload,0x63,sizeof payload);
    if(pwrite(in,payload,sizeof payload,0)!=(ssize_t)sizeof payload)exit(2);
    seal(out,F_SEAL_GROW);
    off_t from=0,to=0;errno=0;long rc=syscall(SYS_copy_file_range,in,&from,out,&to,8192,0);int saved=rc<0?errno:0;
    result("grow-copy-short",out,rc,saved,4096,0,4096);close(in);close(out);
}
static void denied_write(const char *name, int seals, off_t offset) {
    int fd = fresh(4096);
    seal(fd, seals);
    errno = 0;
    long rc = pwrite(fd, "X", 1, offset);
    int saved = rc < 0 ? errno : 0;
    result(name, fd, rc, saved, -1, EPERM, 4096);
    close(fd);
}
static void denied_truncate(const char *name, int seals, off_t size) {
    int fd = fresh(4096);
    seal(fd, seals);
    errno = 0;
    long rc = ftruncate(fd, size);
    int saved = rc < 0 ? errno : 0;
    result(name, fd, rc, saved, -1, EPERM, 4096);
    close(fd);
}
int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    denied_write("write-seal-blocks-pwrite", F_SEAL_WRITE, 0);
    denied_write("future-write-seal-blocks-pwrite", F_SEAL_FUTURE_WRITE, 0);
    denied_write("grow-seal-blocks-write-past-eof", F_SEAL_GROW, 4096);
    denied_truncate("grow-seal-blocks-truncate", F_SEAL_GROW, 8192);
    denied_truncate("shrink-seal-blocks-truncate", F_SEAL_SHRINK, 0);
    short_write(4096,"grow-write-aligned");short_write(4100,"grow-write-partial-eof");
    allocation("write-seal-allows-allocation",F_SEAL_WRITE,0,0,0,4096);
    allocation("unsupported-zero-no-size-change",F_SEAL_WRITE,FALLOC_FL_ZERO_RANGE,-1,EOPNOTSUPP,0);
    allocation("keep-size-honors-grow",F_SEAL_GROW,FALLOC_FL_KEEP_SIZE,-1,EPERM,0);
    map_capability();short_copy();return failures?1:0;
}
