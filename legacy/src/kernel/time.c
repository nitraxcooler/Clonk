#include "kernel/time.h"

#include <stddef.h>
#include <stdint.h>

#include "boot/limine.h"
#include "lib/mem.h"

#define CLONK_TIME_TICK_RATE 100U
#define CLONK_TIME_NANOS_PER_SECOND 1000000000ULL

extern volatile struct limine_date_at_boot_request limine_date_at_boot_request;

static int64_t boot_timestamp;
static uint64_t uptime_ticks;

void time_init(void) {
    boot_timestamp = 0;
    uptime_ticks = 0U;
    if (limine_date_at_boot_request.response != NULL) {
        boot_timestamp = limine_date_at_boot_request.response->timestamp;
    }
}

void time_tick(void) {
    if (uptime_ticks != UINT64_MAX) ++uptime_ticks;
}

void time_now(clonk_time_info *info) {
    if (info == NULL) return;
    memset(info, 0, sizeof(*info));
    info->boot_timestamp = boot_timestamp;
    info->uptime_ticks = uptime_ticks;
    info->tick_rate_hz = CLONK_TIME_TICK_RATE;
    info->unix_seconds = boot_timestamp +
                         (int64_t)(uptime_ticks / CLONK_TIME_TICK_RATE);
    info->nanoseconds = (uptime_ticks % CLONK_TIME_TICK_RATE) *
                        (CLONK_TIME_NANOS_PER_SECOND / CLONK_TIME_TICK_RATE);
}
