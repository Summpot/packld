#pragma once
#include <stddef.h>
#define malloc(n) ((void *)0)
#define calloc(n,s) ((void *)0)
#define free(p) ((void)(p))
