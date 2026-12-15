//! A blank that is not a complete velocity block is the next frame.
//! Non-UTF-8 in that lookahead must not drop the coordinate frame.

use readcon_core::iterators::ConFrameIterator;
use readcon_core::stream::ConFrameReader;
use std::io::Cursor;

fn one_atom() -> Vec<u8> {
    b"user\n{\"con_spec_version\":2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n\
Coordinates of Component 1\n0 0 0 0 0\n"
        .to_vec()
}

fn assert_frame_then_utf8(bytes: &[u8]) {
    let mut it = ConFrameIterator::from_bytes(bytes);
    let frame = it.next().expect("a frame").expect("coordinate frame");
    assert_eq!(frame.atom_data.len(), 1);
    assert!(!frame.has_velocities());
    let err = it.next().expect("the next frame").expect_err("utf-8");
    assert_eq!(err.class_name(), "ValidationError");
    assert!(err.to_string().contains("invalid UTF-8"), "{err}");

    for size in [1usize, 7, 8, 13, 64, 4096] {
        let mut reader = ConFrameReader::with_read_size(Cursor::new(bytes), size);
        let frame = reader
            .next()
            .unwrap_or_else(|| panic!("size {size} ended"))
            .unwrap_or_else(|err| panic!("size {size} dropped the frame: {err}"));
        assert_eq!(frame.atom_data.len(), 1, "size {size}");
        assert!(!frame.has_velocities(), "size {size}");
        let err = reader
            .next()
            .unwrap_or_else(|| panic!("size {size} missing the next error"))
            .expect_err("utf-8");
        let msg = err.to_string();
        assert!(msg.contains("invalid UTF-8"), "size {size}: {msg}");
        assert!(reader.next().is_none(), "size {size}");
    }
}

#[test]
fn bad_byte_after_symbol_yields_the_coordinate_frame() {
    let mut bytes = one_atom();
    bytes.extend(b"\nH\n");
    bytes.push(0xff);
    bytes.push(b'\n');
    assert_frame_then_utf8(&bytes);
}

#[test]
fn bad_symbol_byte_yields_the_coordinate_frame() {
    let mut bytes = one_atom();
    bytes.extend(b"\n");
    bytes.push(0xff);
    bytes.extend(b"\nVelocities of Component 1\n0 0 0 0 0\n");
    assert_frame_then_utf8(&bytes);
}

#[test]
fn bad_byte_inside_the_velocity_label_yields_the_frame() {
    let mut bytes = one_atom();
    bytes.extend(b"\nH\nVelocit");
    bytes.push(0xff);
    bytes.extend(b"es of Component 1\n0 0 0 0 0\n");
    assert_frame_then_utf8(&bytes);
}

/// `\n\xff\nnext\n` after a one-atom version-2 frame, including read size 8.
#[test]
fn bad_line_then_text_yields_the_frame_at_read_size_8() {
    let mut bytes = one_atom();
    bytes.extend(b"\n");
    bytes.push(0xff);
    bytes.extend(b"\nnext\n");
    assert_frame_then_utf8(&bytes);
}
