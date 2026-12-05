//! User/kernel memory copy helpers.
//!
//! Rust port of `src/kernel/usercopy.c`.  These helpers validate that a
//! user range is mapped with the required permissions in the given address
//! space, then copy bytes directly.  They rely on the user range being
//! reachable in the current address space context (same assumption as the C
//! original).

use core::ffi::c_void;

use crate::mem::memcpy;
use crate::vmm::{vm_user_range_valid, vm_user_range_writable};

#[no_mangle]
pub unsafe extern "C" fn user_copy_from(address_space: u64, kernel_destination: *mut c_void,
                                        user_source: u64, length: usize) -> bool {
    if length == 0 {
        return true;
    }
    if kernel_destination.is_null()
        || !vm_user_range_valid(address_space, user_source, length as u64)
    {
        return false;
    }
    memcpy(kernel_destination, user_source as *const c_void, length);
    true
}

#[no_mangle]
pub unsafe extern "C" fn user_copy_to(address_space: u64, user_destination: u64,
                                      kernel_source: *const c_void, length: usize) -> bool {
    if length == 0 {
        return true;
    }
    if kernel_source.is_null()
        || !vm_user_range_writable(address_space, user_destination, length as u64)
    {
        return false;
    }
    memcpy(user_destination as *mut c_void, kernel_source, length);
    true
}
