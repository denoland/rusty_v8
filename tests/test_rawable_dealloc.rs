//! Checks the layout used to free the buffers behind
//! `new_backing_store_from_bytes`. It lives in its own test binary because it
//! installs a global allocator.

#![cfg(not(feature = "v8_enable_sandbox"))]

use std::alloc::GlobalAlloc;
use std::alloc::Layout;
use std::alloc::System;
use std::sync::atomic::AtomicPtr;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

static WATCHED: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static FREED_SIZE: AtomicUsize = AtomicUsize::new(0);

struct RecordingAllocator;

unsafe impl GlobalAlloc for RecordingAllocator {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    unsafe { System.alloc(layout) }
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    if ptr == WATCHED.load(Ordering::SeqCst) {
      FREED_SIZE.store(layout.size(), Ordering::SeqCst);
      WATCHED.store(std::ptr::null_mut(), Ordering::SeqCst);
    }
    unsafe { System.dealloc(ptr, layout) }
  }
}

#[global_allocator]
static ALLOCATOR: RecordingAllocator = RecordingAllocator;

#[test]
fn backing_store_frees_buffer_with_its_allocation_size() {
  let platform = v8::new_default_platform(0, false).make_shared();
  v8::V8::initialize_platform(platform);
  v8::V8::initialize();

  macro_rules! check {
    ($data:expr) => {{
      let data = $data;
      let size = std::mem::size_of_val(&data[..]);
      FREED_SIZE.store(0, Ordering::SeqCst);
      WATCHED.store(data.as_ptr() as *mut u8, Ordering::SeqCst);
      drop(v8::ArrayBuffer::new_backing_store_from_bytes(data));
      assert_eq!(FREED_SIZE.load(Ordering::SeqCst), size);
    }};
  }

  check!(vec![1u8; 4]);
  check!(vec![1u16; 4]);
  check!(vec![1u32; 4].into_boxed_slice());
  check!(vec![1.0f64; 4]);
}
