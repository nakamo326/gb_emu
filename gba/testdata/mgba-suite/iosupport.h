// devkitARM の newlib だけにある sys/iosupport.h の代わり。suite の src/mgba.c が触る範囲だけを置く。
#pragma once
#include <reent.h>
#include <sys/types.h>
typedef struct {
    const char *name;
    size_t structSize;
    int (*open_r)(struct _reent *, void *, const char *, int, int);
    int (*close_r)(struct _reent *, void *);
    ssize_t (*write_r)(struct _reent *, void *, const char *, size_t);
} devoptab_t;
enum { STD_IN, STD_OUT, STD_ERR, STD_MAX = 16 };
static const devoptab_t *devoptab_list[STD_MAX];
