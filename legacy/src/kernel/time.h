#ifndef CLONK_KERNEL_TIME_H
#define CLONK_KERNEL_TIME_H

#include <stdint.h>

#include "abi/syscall.h"

void time_init(void);
void time_tick(void);
void time_now(clonk_time_info *info);

#endif
