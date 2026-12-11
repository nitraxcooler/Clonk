//! Kernel timekeeping.
//!
//! Rust port of `src/kernel/time.c`.  The PIT/IRQ path calls [`time_tick`]
//! 100 times per second; [`time_now`] fills the userspace-visible
//! `clonk_time_info` structure.

use core::ptr;

#[repr(C)]
pub struct ClonkTimeInfo {
    pub unix_seconds: i64,
    pub nanoseconds: u64,
    pub boot_timestamp: i64,
    pub uptime_ticks: u64,
    pub tick_rate_hz: u32,
}

#[repr(C)]
struct LimineDateAtBootResponse {
    revision: u64,
    timestamp: i64,
}

#[repr(C)]
struct LimineDateAtBootRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut LimineDateAtBootResponse,
}

extern "C" {
    static limine_date_at_boot_request: LimineDateAtBootRequest;
}

const TICK_RATE: u32 = 100;
const NANOS_PER_SECOND: u64 = 1_000_000_000;

static mut BOOT_TIMESTAMP: i64 = 0;
static mut UPTIME_TICKS: u64 = 0;

#[no_mangle]
pub unsafe extern "C" fn time_init() {
    BOOT_TIMESTAMP = 0;
    UPTIME_TICKS = 0;
    let response = limine_date_at_boot_request.response;
    if !response.is_null() {
        BOOT_TIMESTAMP = (*response).timestamp;
    }
}

#[no_mangle]
pub unsafe extern "C" fn time_tick() {
    if UPTIME_TICKS != u64::MAX {
        UPTIME_TICKS += 1;
    }
}

/// Raw PIT tick counter; cheap enough for polling loops.
#[no_mangle]
pub unsafe extern "C" fn time_uptime_ticks() -> u64 {
    UPTIME_TICKS
}

#[no_mangle]
pub unsafe extern "C" fn time_now(info: *mut ClonkTimeInfo) {
    if info.is_null() {
        return;
    }
    ptr::write_bytes(info as *mut u8, 0, core::mem::size_of::<ClonkTimeInfo>());
    (*info).boot_timestamp = BOOT_TIMESTAMP;
    (*info).uptime_ticks = UPTIME_TICKS;
    (*info).tick_rate_hz = TICK_RATE;
    (*info).unix_seconds = BOOT_TIMESTAMP + (UPTIME_TICKS / TICK_RATE as u64) as i64;
    (*info).nanoseconds =
        (UPTIME_TICKS % TICK_RATE as u64) * (NANOS_PER_SECOND / TICK_RATE as u64);
}
