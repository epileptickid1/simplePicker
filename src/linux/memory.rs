//! Keeps the memory of this program small. On Linux the allocator would take it in huge pages and
//! keep what is free for later: a list with 200 MB of logs would need 60 MB instead of 6.

use std::ffi::{c_int, c_long};

/// These are not to change with another version of it.
/// <https://github.com/microsoft/mimalloc/blob/main/include/mimalloc.h>
const ARENA_EAGER_COMMIT: c_int = 4;
const PURGE_DELAY: c_int = 15;

/// Linux calls what is in this section before `main`: the allocator takes its first memory there.
#[used]
#[unsafe(link_section = ".init_array.00000")]
static BEFORE_MAIN: extern "C" fn() = before_main;

extern "C" fn before_main() {
    for option in [ARENA_EAGER_COMMIT, PURGE_DELAY] {
        // SAFETY: only numbers are passed, and there are no other threads yet.
        unsafe { mi_option_set(option, 0) };
    }
}

unsafe extern "C" {
    fn mi_option_set(option: c_int, value: c_long);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_allocator_was_told_before_main() {
        unsafe extern "C" {
            fn mi_option_get(option: c_int) -> c_long;
        }
        for option in [ARENA_EAGER_COMMIT, PURGE_DELAY] {
            // SAFETY: only a number is passed.
            assert_eq!(unsafe { mi_option_get(option) }, 0);
        }
    }
}
