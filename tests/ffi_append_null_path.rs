//! A null path to an append writer records a last error.
//!
//! The header promises that the most recent NULL return stores
//! `rkr_last_error`, as `create_writer_from_path_c` does.

use readcon_core::ffi::{
    RKRStatus, create_writer_from_path_append_c, create_writer_from_path_append_with_precision_c,
    create_writer_from_path_c, rkr_clear_error, rkr_last_error,
};
use std::ptr;

fn stored_error_code() -> Option<i32> {
    let error = rkr_last_error();
    if error.is_null() {
        None
    } else {
        Some(unsafe { (*error).code })
    }
}

#[test]
fn the_plain_writer_records_a_null_path() {
    rkr_clear_error();
    assert!(unsafe { create_writer_from_path_c(ptr::null()) }.is_null());
    assert!(stored_error_code().is_some());
}

#[test]
fn the_append_writer_records_a_null_path() {
    rkr_clear_error();
    assert!(unsafe { create_writer_from_path_c(ptr::null()) }.is_null());
    let plain = stored_error_code();
    rkr_clear_error();
    assert!(unsafe { create_writer_from_path_append_c(ptr::null()) }.is_null());
    assert!(stored_error_code().is_some());
    assert_eq!(
        stored_error_code(),
        plain,
        "same status as the plain writer"
    );
}

#[test]
fn the_append_writer_with_precision_records_a_null_path() {
    rkr_clear_error();
    assert!(unsafe { create_writer_from_path_append_with_precision_c(ptr::null(), 6) }.is_null());
    assert_eq!(
        stored_error_code(),
        Some(RKRStatus::RKR_STATUS_INTERNAL_ERROR as i32)
    );
}
