// Copyright 2019-2021 the Deno authors. All rights reserved. MIT license.
use std::any::type_name;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::convert::{Into, TryFrom, TryInto};
use std::ffi::CStr;
use std::ffi::c_void;
use std::hash::Hash;
use std::mem::MaybeUninit;
use std::os::raw::c_char;
use std::pin::pin;
use std::ptr::addr_of_mut;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use v8::AccessorConfiguration;
use v8::fast_api;

// TODO(piscisaureus): Ideally there would be no need to import this trait.
use v8::MapFnTo;

mod setup {
  use std::sync::Once;
  use std::sync::RwLock;
  use std::sync::RwLockReadGuard;
  use std::sync::RwLockWriteGuard;

  static PROCESS_LOCK: RwLock<()> = RwLock::new(());

  /// Set up global state for a test that can run in parallel with other tests.
  pub(super) fn parallel_test() -> SetupGuard<RwLockReadGuard<'static, ()>> {
    initialize_once();
    SetupGuard::new(PROCESS_LOCK.read().unwrap())
  }

  /// Set up global state for a test that must be the only test running.
  pub(super) fn sequential_test() -> SetupGuard<RwLockWriteGuard<'static, ()>> {
    initialize_once();
    SetupGuard::new(PROCESS_LOCK.write().unwrap())
  }

  fn initialize_once() {
    static START: Once = Once::new();
    START.call_once(|| {
      assert!(v8::icu::set_common_data_78(align_data::include_aligned!(
        align_data::Align16,
        "../third_party/icu/common/icudtl.dat"
      ))
      .is_ok());
      v8::V8::set_flags_from_string(
        "--no_freeze_flags_after_init --expose_gc --harmony-shadow-realm --allow_natives_syntax --turbo_fast_api_calls --js-source-phase-imports",
      );
      v8::V8::initialize_platform(
        v8::new_unprotected_default_platform(0, false).make_shared(),
      );
      v8::V8::initialize();
      fn on_error(file: &str, line: i32, message: &str) {
        panic!("# FATAL in {file}:{line}\n# {message}");
      }
      v8::V8::set_fatal_error_handler(on_error);
    });
  }

  #[must_use]
  pub(super) struct SetupGuard<G> {
    _inner: G,
  }

  impl<G> SetupGuard<G> {
    fn new(inner: G) -> Self {
      Self { _inner: inner }
    }
  }
}

#[test]
fn handle_scope_nested() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope1, isolate);

    {
      v8::scope!(let _scope2, scope1);
    }
  }
}

#[test]
#[allow(clippy::float_cmp)]
fn handle_scope_numbers() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope1, isolate);

    let l1 = v8::Integer::new(scope1, -123);
    let l2 = v8::Integer::new_from_unsigned(scope1, 456);
    {
      v8::scope!(let scope, scope1);

      let l3 = v8::Number::new(scope, 78.9);
      let l4 = l1.cast::<v8::Int32>();
      let l5 = l2.cast::<v8::Uint32>();
      assert_eq!(l1.value(), -123);
      assert_eq!(l2.value(), 456);
      assert_eq!(l3.value(), 78.9);
      assert_eq!(l4.value(), -123);
      assert_eq!(l5.value(), 456);
      assert_eq!(v8::Number::value(&l1), -123f64);
      assert_eq!(v8::Number::value(&l2), 456f64);
    }
  }
}

#[test]
fn global_handles() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  let g1: v8::Global<v8::String>;
  let mut g2: Option<v8::Global<v8::Integer>> = None;
  let g3: v8::Global<v8::Integer>;
  let g4: v8::Global<v8::Integer>;
  let mut g5: Option<v8::Global<v8::Integer>> = None;
  let g6;
  {
    v8::scope!(let scope, isolate);

    let l1 = v8::String::new(scope, "bla").unwrap();
    let l2 = v8::Integer::new(scope, 123);
    g1 = v8::Global::new(scope, l1);
    g2.replace(v8::Global::new(scope, l2));
    g3 = v8::Global::new(scope, g2.as_ref().unwrap());
    g4 = v8::Global::new(scope, l2);
    let l5 = v8::Integer::new(scope, 100);
    g5.replace(v8::Global::new(scope, l5));
    g6 = g1.clone();
  }
  {
    v8::scope!(let scope, isolate);

    assert_eq!(unsafe { g1.open(scope) }.to_rust_string_lossy(scope), "bla");
    assert_eq!(unsafe { g2.as_ref().unwrap().open(scope) }.value(), 123);
    assert_eq!(unsafe { g3.open(scope) }.value(), 123);
    assert_eq!(unsafe { g4.open(scope) }.value(), 123);
    {
      let num = unsafe { g5.as_ref().unwrap().open(scope) };
      assert_eq!(num.value(), 100);
    }
    g5.take();
    assert!(g6 == g1);
    assert_eq!(unsafe { g6.open(scope) }.to_rust_string_lossy(scope), "bla");
  }
  {
    let g1_ptr = g1.clone().into_raw();
    let g1_reconstructed = unsafe { v8::Global::from_raw(isolate, g1_ptr) };
    assert_eq!(g1, g1_reconstructed);
  }
}

#[test]
fn global_from_into_raw() {
  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let (raw, weak) = {
    v8::scope!(let scope, scope);

    let local = v8::Object::new(scope);
    let global = v8::Global::new(scope, local);

    let weak = v8::Weak::new(scope, &global);
    let raw = global.into_raw();
    (raw, weak)
  };

  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  assert!(!weak.is_empty());

  {
    let reconstructed = unsafe { v8::Global::from_raw(scope, raw) };

    let global_from_weak = weak.to_global(scope).unwrap();
    assert_eq!(global_from_weak, reconstructed);
  }

  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  assert!(weak.is_empty());
}

#[test]
fn local_handle_deref() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  let key = v8::String::new(scope, "key").unwrap();
  let obj: v8::Local<v8::Object> = v8::Object::new(scope);
  obj.get(scope, key.into());
}

#[test]
fn v8_string_is_not_sync() {
  trait AmbiguousIfImpl<A> {
    fn some_item() {}
  }

  impl<T: ?Sized> AmbiguousIfImpl<()> for T {}

  #[allow(dead_code)]
  struct Invalid;
  impl<T: ?Sized + Sync> AmbiguousIfImpl<Invalid> for T {}

  // If `v8::String` implements `Sync`, both impls above apply and this becomes
  // ambiguous. `v8::String: !Sync` also means `&v8::String: !Send`.
  let _ = <v8::String as AmbiguousIfImpl<_>>::some_item;
}

#[test]
fn global_handle_drop() {
  let _setup_guard = setup::parallel_test();

  // Global 'g1' will be dropped _after_ the Isolate has been disposed.
  #[allow(clippy::needless_late_init)]
  let _g1: v8::Global<v8::String>;

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let l1 = v8::String::new(scope, "foo").unwrap();
  _g1 = v8::Global::new(scope, l1);

  // Global 'g2' will be dropped _before_ the Isolate has been disposed.
  let l2 = v8::String::new(scope, "bar").unwrap();
  let _g2 = v8::Global::new(scope, l2);
}

#[test]
fn new_from_utf8_simd_transcode() {
  // Exercises new_from_utf8's simdutf Latin-1 / UTF-16 transcode paths (>=
  // threshold, non-ASCII) and the invalid-UTF-8 lossy fallback.
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  // Latin-1 (one-byte) path: accented text, all code points <= U+00FF.
  let s = "café ".repeat(8);
  assert_eq!(
    v8::String::new(scope, &s)
      .unwrap()
      .to_rust_string_lossy(scope),
    s
  );

  // UTF-16 (two-byte) path: CJK.
  let s = "世界".repeat(8);
  assert_eq!(
    v8::String::new(scope, &s)
      .unwrap()
      .to_rust_string_lossy(scope),
    s
  );

  // Mixed BMP + supplementary (emoji => surrogate pairs) -> UTF-16 path.
  let s = "hi 🦕 世界!".repeat(3);
  assert_eq!(
    v8::String::new(scope, &s)
      .unwrap()
      .to_rust_string_lossy(scope),
    s
  );

  // Invalid UTF-8 (>= threshold, non-ASCII) -> V8's lossy NewFromUtf8.
  let invalid = b"valid_ascii_prefix_\xFF\xFE_invalid_tail";
  let got =
    v8::String::new_from_utf8(scope, invalid, v8::NewStringType::Normal)
      .unwrap()
      .to_rust_string_lossy(scope);
  assert!(got.starts_with("valid_ascii_prefix_"));
  assert!(got.ends_with("_invalid_tail"));
  assert!(got.contains('\u{FFFD}'));
}

#[test]
fn one_byte_string_paths_round_trip() {
  // Locks the one-byte fast paths against silent corruption:
  //  - SIMD ASCII detection in new_from_utf8 / onebyte_is_ascii, including the
  //    32-byte early-reject head/tail split,
  //  - fused Latin-1 -> UTF-8 transcode in to_rust_string_lossy, and
  //  - to_rust_cow_lossy borrow + owned-overflow branches.
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  let mut cases: Vec<(std::string::String, std::string::String)> = Vec::new();

  // One-byte (Latin-1) V8 strings at EXACT code-point counts straddling the
  // 128 simdutf crossover and 4096 fuse threshold (strictly below / at / above),
  // plus sizes under the 32-byte early-reject window. `"a"` -> pure ASCII;
  // `"é"` -> every code point non-ASCII (1 one-byte unit, 2 UTF-8 bytes each).
  for n in [
    1usize, 2, 3, 31, 32, 33, 127, 128, 129, 500, 4095, 4096, 4097, 8000,
  ] {
    cases.push(("a".repeat(n), format!("ascii n={n}")));
    cases.push(("é".repeat(n), format!("latin1 n={n}")));
  }

  // Head/tail split: ASCII for the first >=32 bytes, then a non-ASCII byte past
  // the 32-byte early-reject window, so the simdutf `validate_ascii(&bytes[32..])`
  // remainder scan (not the inline head check) is what must reject. A one-byte
  // V8 string (all code points <= 0xFF). An off-by-one in the `bytes[head..]`
  // offset would round-trip fine on the corpus above without these.
  for k in [32usize, 33, 40, 200, 5000] {
    cases.push(("a".repeat(k) + "é", format!("ascii_head{k}_then_latin1")));
  }

  // Two-byte V8 strings (BMP + supplementary) -> the TwoByte ValueView / wtf16
  // paths, not the one-byte thresholds above.
  for n in [1usize, 200, 5000] {
    cases.push(("世界".repeat(n), format!("twobyte n={n}")));
    cases.push(("🦕".repeat(n), format!("emoji n={n}")));
  }

  const N: usize = 1 << 16; // fits 2x the largest case above
  let mut buf = [MaybeUninit::<u8>::uninit(); N];
  for (s, label) in &cases {
    let s = s.as_str();
    // new(): V8 picks one-byte vs two-byte from content.
    let local = v8::String::new(scope, s).unwrap();
    assert_eq!(local.to_rust_string_lossy(scope), s, "string_lossy {label}");
    assert_eq!(
      &*local.to_rust_cow_lossy(scope, &mut buf),
      s,
      "cow_lossy {label}"
    );
    // new_from_utf8(): exercises onebyte_is_ascii / SIMD ASCII detection.
    let from_utf8 =
      v8::String::new_from_utf8(scope, s.as_bytes(), v8::NewStringType::Normal)
        .unwrap();
    assert_eq!(
      from_utf8.to_rust_string_lossy(scope),
      s,
      "from_utf8 {label}"
    );
  }

  // Cow owned-overflow: a buffer smaller than the input forces the owned
  // branches instead of borrowing — `bytes.len() > N` (ASCII) and
  // `utf8_len > N` -> `latin1_to_cow_str` owned. Both must still round-trip.
  const SMALL_N: usize = 256;
  let mut small = [MaybeUninit::<u8>::uninit(); SMALL_N];
  for (s, label) in [
    ("a".repeat(1000), "ascii owned"),
    ("é".repeat(1000), "latin1 owned"),
  ] {
    let local = v8::String::new(scope, &s).unwrap();
    assert_eq!(
      &*local.to_rust_cow_lossy(scope, &mut small),
      s.as_str(),
      "cow_lossy {label}"
    );
  }
}

#[test]
fn test_string() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    // Ensure that a Latin-1 string correctly round-trips
    v8::scope!(let scope, isolate);

    let reference = "\u{00a0}";
    assert_eq!(2, reference.len());
    let local = v8::String::new(scope, reference).unwrap();
    assert_eq!(1, local.length());
    assert_eq!(2, local.utf8_length(scope));
    // Should round-trip to UTF-8
    assert_eq!(2, local.to_rust_string_lossy(scope).len());
    let mut buf: [MaybeUninit<u8>; 0] = [];
    assert_eq!(2, local.to_rust_cow_lossy(scope, &mut buf).len());
    let mut buf = [MaybeUninit::uninit(); 10];
    assert_eq!(2, local.to_rust_cow_lossy(scope, &mut buf).len());
  }
  {
    v8::scope!(let scope, isolate);

    let reference = "Hello 🦕 world!";
    let local = v8::String::new(scope, reference).unwrap();
    assert_eq!(15, local.length());
    assert_eq!(17, local.utf8_length(scope));
    assert_eq!(reference, local.to_rust_string_lossy(scope));
    let mut vec = vec![0; 17];
    let mut processed_characters = 0;
    assert_eq!(
      17,
      local.write_utf8_v2(
        scope,
        &mut vec,
        v8::WriteFlags::empty(),
        Some(&mut processed_characters)
      )
    );
    assert_eq!(15, processed_characters);
    let mut u16_buffer = [0u16; 16];
    local.write_v2(scope, 0, &mut u16_buffer, v8::WriteFlags::empty());
    assert_eq!(
      String::from(reference),
      String::from_utf16(&u16_buffer[..15]).unwrap()
    );
  }
  {
    v8::scope!(let scope, isolate);

    let local = v8::String::empty(scope);
    assert_eq!(0, local.length());
    assert_eq!(0, local.utf8_length(scope));
    assert_eq!("", local.to_rust_string_lossy(scope));
  }
  {
    v8::scope!(let scope, isolate);

    let local =
      v8::String::new_from_utf8(scope, b"", v8::NewStringType::Normal).unwrap();
    assert_eq!(0, local.length());
    assert_eq!(0, local.utf8_length(scope));
    assert_eq!("", local.to_rust_string_lossy(scope));
  }
  {
    v8::scope!(let scope, isolate);

    let local =
      v8::String::new_from_one_byte(scope, b"foo", v8::NewStringType::Normal)
        .unwrap();
    assert_eq!(3, local.length());
    assert_eq!(3, local.utf8_length(scope));
    let mut buffer = [0u8; 3];
    local.write_one_byte_v2(scope, 0, &mut buffer, v8::WriteFlags::empty());
    assert_eq!(b"foo", &buffer);
    assert_eq!("foo", local.to_rust_string_lossy(scope));
  }
  {
    v8::scope!(let scope, isolate);

    let local = v8::String::new_from_two_byte(
      scope,
      &[0xD83E, 0xDD95],
      v8::NewStringType::Normal,
    )
    .unwrap();
    assert_eq!(2, local.length());
    assert_eq!(4, local.utf8_length(scope));
    assert_eq!("🦕", local.to_rust_string_lossy(scope));
  }
  {
    v8::scope!(let scope, isolate);

    let mut buffer = Vec::with_capacity(v8::String::MAX_LENGTH);
    for _ in 0..buffer.capacity() / 4 {
      // U+10348 in UTF-8
      buffer.push(0xF0_u8);
      buffer.push(0x90_u8);
      buffer.push(0x8D_u8);
      buffer.push(0x88_u8);
    }
    let local =
      v8::String::new_from_utf8(scope, &buffer, v8::NewStringType::Normal)
        .unwrap();
    // U+10348 is 2 UTF-16 code units, which is the unit of v8::String.length().
    assert_eq!(v8::String::MAX_LENGTH / 2, local.length());
    assert_eq!(
      buffer.as_slice(),
      local.to_rust_string_lossy(scope).as_bytes()
    );

    let mut too_long = Vec::with_capacity(v8::String::MAX_LENGTH + 4);
    for _ in 0..too_long.capacity() / 4 {
      // U+10348 in UTF-8
      too_long.push(0xF0_u8);
      too_long.push(0x90_u8);
      too_long.push(0x8D_u8);
      too_long.push(0x88_u8);
    }

    let none =
      v8::String::new_from_utf8(scope, &too_long, v8::NewStringType::Normal);
    assert!(none.is_none());
  }
  {
    v8::scope!(let scope, isolate);

    let invalid_sequence_identifier = v8::String::new_from_utf8(
      scope,
      &[0xa0, 0xa1],
      v8::NewStringType::Normal,
    );
    assert!(invalid_sequence_identifier.is_some());
    let invalid_sequence_identifier = invalid_sequence_identifier.unwrap();
    assert_eq!(invalid_sequence_identifier.length(), 2);

    let invalid_3_octet_sequence = v8::String::new_from_utf8(
      scope,
      &[0xe2, 0x28, 0xa1],
      v8::NewStringType::Normal,
    );
    assert!(invalid_3_octet_sequence.is_some());
    let invalid_3_octet_sequence = invalid_3_octet_sequence.unwrap();
    assert_eq!(invalid_3_octet_sequence.length(), 3);

    let invalid_3_octet_sequence = v8::String::new_from_utf8(
      scope,
      &[0xe2, 0x82, 0x28],
      v8::NewStringType::Normal,
    );
    assert!(invalid_3_octet_sequence.is_some());
    let invalid_3_octet_sequence = invalid_3_octet_sequence.unwrap();
    assert_eq!(invalid_3_octet_sequence.length(), 2);

    let invalid_4_octet_sequence = v8::String::new_from_utf8(
      scope,
      &[0xf0, 0x28, 0x8c, 0xbc],
      v8::NewStringType::Normal,
    );
    assert!(invalid_4_octet_sequence.is_some());
    let invalid_4_octet_sequence = invalid_4_octet_sequence.unwrap();
    assert_eq!(invalid_4_octet_sequence.length(), 4);

    let invalid_4_octet_sequence = v8::String::new_from_utf8(
      scope,
      &[0xf0, 0x90, 0x28, 0xbc],
      v8::NewStringType::Normal,
    );
    assert!(invalid_4_octet_sequence.is_some());
    let invalid_4_octet_sequence = invalid_4_octet_sequence.unwrap();
    assert_eq!(invalid_4_octet_sequence.length(), 3);

    let invalid_4_octet_sequence = v8::String::new_from_utf8(
      scope,
      &[0xf0, 0x28, 0x8c, 0x28],
      v8::NewStringType::Normal,
    );
    assert!(invalid_4_octet_sequence.is_some());
    let invalid_4_octet_sequence = invalid_4_octet_sequence.unwrap();
    assert_eq!(invalid_4_octet_sequence.length(), 4);

    let valid_5_octet_sequence = v8::String::new_from_utf8(
      scope,
      &[0xf8, 0xa1, 0xa1, 0xa1, 0xa1],
      v8::NewStringType::Normal,
    );
    assert!(valid_5_octet_sequence.is_some());
    let invalid_4_octet_sequence = valid_5_octet_sequence.unwrap();
    assert_eq!(invalid_4_octet_sequence.length(), 5);

    let valid_6_octet_sequence = v8::String::new_from_utf8(
      scope,
      &[0xfc, 0xa1, 0xa1, 0xa1, 0xa1, 0xa1],
      v8::NewStringType::Normal,
    );
    assert!(valid_6_octet_sequence.is_some());
    let invalid_4_octet_sequence = valid_6_octet_sequence.unwrap();
    assert_eq!(invalid_4_octet_sequence.length(), 6);
  }
  {
    v8::scope!(let scope, isolate);

    let s = "Lorem ipsum dolor sit amet. Qui inventore debitis et voluptas cupiditate qui recusandae molestias et ullam possimus";
    let one_byte = v8::String::new_from_one_byte(
      scope,
      s.as_bytes(),
      v8::NewStringType::Normal,
    )
    .unwrap();

    // Does not fit
    let mut buffer = [MaybeUninit::uninit(); 10];
    let cow = one_byte.to_rust_cow_lossy(scope, &mut buffer);
    assert!(matches!(cow, Cow::Owned(_)));
    assert_eq!(s, cow);

    // Fits
    let mut buffer = [MaybeUninit::uninit(); 1000];
    let cow = one_byte.to_rust_cow_lossy(scope, &mut buffer);
    assert!(matches!(cow, Cow::Borrowed(_)));
    assert_eq!(s, cow);

    // Long one-byte strings (>= threshold) exercise the simdutf ASCII path.
    let long_ascii = "a".repeat(200);
    let s_ascii = v8::String::new(scope, &long_ascii).unwrap();
    let mut buffer = [MaybeUninit::uninit(); 1000];
    let cow = s_ascii.to_rust_cow_lossy(scope, &mut buffer);
    assert!(matches!(cow, Cow::Borrowed(_)));
    assert_eq!(long_ascii, cow);

    let long_latin1 = "\u{00e9}".repeat(200);
    let s_latin1 = v8::String::new(scope, &long_latin1).unwrap();
    let mut buffer = [MaybeUninit::uninit(); 1000];
    let cow = s_latin1.to_rust_cow_lossy(scope, &mut buffer);
    assert_eq!(long_latin1, cow);

    let s = "🦕 Lorem ipsum dolor sit amet. Qui inventore debitis et voluptas cupiditate qui recusandae molestias et ullam possimus";
    let two_bytes =
      v8::String::new_from_utf8(scope, s.as_bytes(), v8::NewStringType::Normal)
        .unwrap();

    // Does not fit
    let mut buffer = [MaybeUninit::uninit(); 10];
    let cow = two_bytes.to_rust_cow_lossy(scope, &mut buffer);
    assert!(matches!(cow, Cow::Owned(_)));
    assert_eq!(s, cow);

    // Fits
    let mut buffer = [MaybeUninit::uninit(); 1000];
    let cow = two_bytes.to_rust_cow_lossy(scope, &mut buffer);
    assert!(matches!(cow, Cow::Borrowed(_)));
    assert_eq!(s, cow);
  }
}

#[test]
fn string_write_v2_clamps_offset_and_null() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let s = v8::String::new_from_one_byte(
    scope,
    b"ABCDEFGHIJKLMNOP",
    v8::NewStringType::Normal,
  )
  .unwrap();

  // #2100: offset must shrink the copy. A buffer the size of the whole
  // string keeps the unread tail intact.
  let mut buf = [0x5A5Au16; 16];
  s.write_v2(scope, 8, &mut buf, v8::WriteFlags::empty());
  assert_eq!(String::from_utf16(&buf[..8]).unwrap(), "IJKLMNOP");
  assert!(buf[8..].iter().all(|&unit| unit == 0x5A5A));

  let mut one = [0x77u8; 16];
  s.write_one_byte_v2(scope, 8, &mut one, v8::WriteFlags::empty());
  assert_eq!(&one[..8], b"IJKLMNOP");
  assert!(one[8..].iter().all(|&unit| unit == 0x77));

  // Offset past the end copies nothing. With kNullTerminate the clamped
  // empty range still stores its NUL in the first slot.
  let mut buf = [0x5A5Au16; 4];
  s.write_v2(scope, 10_000, &mut buf, v8::WriteFlags::empty());
  assert!(buf.iter().all(|&unit| unit == 0x5A5A));
  s.write_v2(scope, 10_000, &mut buf, v8::WriteFlags::kNullTerminate);
  assert_eq!(buf[0], 0);
  assert!(buf[1..].iter().all(|&unit| unit == 0x5A5A));

  // Spare room after the string is not consumed by the reserved NUL.
  let hello = v8::String::new(scope, "hello").unwrap();
  let mut buf = [0x5A5Au16; 8];
  hello.write_v2(scope, 0, &mut buf, v8::WriteFlags::kNullTerminate);
  assert_eq!(String::from_utf16(&buf[..5]).unwrap(), "hello");
  assert_eq!(buf[5], 0);
  assert!(buf[6..].iter().all(|&unit| unit == 0x5A5A));

  // #2102: the NUL stays inside the caller's slice. Each case starts
  // from a fresh sentinel buffer; a later case must not observe an earlier
  // write.
  let mut backing = [0x7777u16; 8];
  {
    let (buf, rest) = backing.split_at_mut(4);
    s.write_v2(scope, 0, buf, v8::WriteFlags::kNullTerminate);
    assert_eq!(buf, [u16::from(b'A'), u16::from(b'B'), u16::from(b'C'), 0]);
    assert_eq!(rest, &[0x7777u16; 4]);
  }
  backing.fill(0x7777);
  {
    let (buf, rest) = backing.split_at_mut(1);
    s.write_v2(scope, 0, buf, v8::WriteFlags::kNullTerminate);
    assert_eq!(buf, &[0]);
    assert_eq!(rest, &[0x7777u16; 7]);
  }
  backing.fill(0x7777);
  {
    let (buf, rest) = backing.split_at_mut(0);
    s.write_v2(scope, 0, buf, v8::WriteFlags::kNullTerminate);
    assert_eq!(rest, &[0x7777u16; 8]);
  }

  let mut backing8 = [0x77u8; 8];
  {
    let (buf, rest) = backing8.split_at_mut(4);
    s.write_one_byte_v2(scope, 0, buf, v8::WriteFlags::kNullTerminate);
    assert_eq!(buf, b"ABC\0");
    assert_eq!(rest, &[0x77u8; 4]);
  }
  backing8.fill(0x77);
  {
    let (buf, rest) = backing8.split_at_mut(4);
    s.write_one_byte_v2(scope, 8, buf, v8::WriteFlags::kNullTerminate);
    assert_eq!(buf, b"IJK\0");
    assert_eq!(rest, &[0x77u8; 4]);
  }
  backing8.fill(0x77);
  {
    let (buf, rest) = backing8.split_at_mut(0);
    s.write_one_byte_v2(scope, 0, buf, v8::WriteFlags::kNullTerminate);
    assert_eq!(rest, &[0x77u8; 8]);
  }

  let mut uninit = [MaybeUninit::new(0x77u8); 8];
  {
    let (buf, _) = uninit.split_at_mut(4);
    s.write_one_byte_uninit_v2(scope, 2, buf, v8::WriteFlags::kNullTerminate);
  }
  let uninit = uninit.map(|byte| unsafe { byte.assume_init() });
  assert_eq!(&uninit, b"CDE\0\x77\x77\x77\x77");

  let mut uninit = [MaybeUninit::new(0x77u8); 4];
  {
    let (buf, _) = uninit.split_at_mut(0);
    s.write_one_byte_uninit_v2(scope, 0, buf, v8::WriteFlags::kNullTerminate);
  }
  let uninit = uninit.map(|byte| unsafe { byte.assume_init() });
  assert_eq!(uninit, [0x77u8; 4]);

  // UTF-16 offset, not a byte offset.
  let dino = v8::String::new(scope, "\u{1f995}AB").unwrap();
  let mut buf = [0x5A5Au16; 4];
  dino.write_v2(scope, 1, &mut buf, v8::WriteFlags::empty());
  assert_eq!(buf, [0xDD95, u16::from(b'A'), u16::from(b'B'), 0x5A5A]);

  // #2100 probe B: a buffer the size of a large string, starting at the
  // midpoint, must not read past the string.
  let n = 1 << 18;
  let data = vec![b'x'; n];
  let long =
    v8::String::new_from_one_byte(scope, &data, v8::NewStringType::Normal)
      .unwrap();
  let mut wide = vec![0x5A5Au16; n];
  long.write_v2(scope, (n / 2) as u32, &mut wide, v8::WriteFlags::empty());
  assert!(wide[..n / 2].iter().all(|&unit| unit == u16::from(b'x')));
  assert!(wide[n / 2..].iter().all(|&unit| unit == 0x5A5A));
}

#[test]
#[allow(clippy::float_cmp)]
fn escapable_handle_scope() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let handle_scope, isolate);

    let context = v8::Context::new(handle_scope, Default::default());
    let context_scope = &mut v8::ContextScope::new(handle_scope, context);

    // After dropping EscapableHandleScope, we should be able to
    // read escaped values.
    let number = {
      let escapable_scope = pin!(v8::EscapableHandleScope::new(context_scope));
      let escapable_scope = &mut escapable_scope.init();
      let number = v8::Number::new(escapable_scope, 78.9);
      escapable_scope.escape(number)
    };
    assert_eq!(number.value(), 78.9);

    let string = {
      let escapable_scope = pin!(v8::EscapableHandleScope::new(context_scope));
      let escapable_scope = &mut escapable_scope.init();
      let string = v8::String::new(escapable_scope, "Hello 🦕 world!").unwrap();
      escapable_scope.escape(string)
    };
    assert_eq!(
      "Hello 🦕 world!",
      string.to_rust_string_lossy(context_scope)
    );

    let string = {
      let escapable_scope = pin!(v8::EscapableHandleScope::new(context_scope));
      let escapable_scope = &mut escapable_scope.init();
      let nested_str_val = {
        let nested_escapable_scope =
          pin!(v8::EscapableHandleScope::new(escapable_scope));
        let nested_escapable_scope = &mut nested_escapable_scope.init();
        let string =
          v8::String::new(nested_escapable_scope, "Hello 🦕 world!").unwrap();
        nested_escapable_scope.escape(string)
      };
      escapable_scope.escape(nested_str_val)
    };
    assert_eq!(
      "Hello 🦕 world!",
      string.to_rust_string_lossy(context_scope)
    );
  }
}

#[test]
#[should_panic(expected = "EscapableHandleScope::escape() called twice")]
fn escapable_handle_scope_can_escape_only_once() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope1, isolate);

  let context = v8::Context::new(scope1, Default::default());
  let scope1 = &mut v8::ContextScope::new(scope1, context);

  let scope = pin!(v8::EscapableHandleScope::new(scope1));
  let scope = &mut scope.init();

  let local1 = v8::Integer::new(scope, -123);
  let escaped1 = scope.escape(local1);
  assert!(escaped1 == local1);

  let local2 = v8::Integer::new(scope, 456);
  let escaped2 = scope.escape(local2);
  assert!(escaped2 == local2);
}

#[test]
fn context_scope() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context1 = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context1);

  assert!(scope.get_current_context() == context1);
  assert!(scope.get_entered_or_microtask_context() == context1);

  {
    let context2 = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context2);

    assert!(scope.get_current_context() == context2);
    assert!(scope.get_entered_or_microtask_context() == context2);
  }

  assert!(scope.get_current_context() == context1);
  assert!(scope.get_entered_or_microtask_context() == context1);
}

#[test]
fn microtasks() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  assert_eq!(isolate.get_microtasks_policy(), v8::MicrotasksPolicy::Auto);
  isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
  assert_eq!(
    isolate.get_microtasks_policy(),
    v8::MicrotasksPolicy::Explicit
  );

  isolate.perform_microtask_checkpoint();

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
    let function = v8::Function::new(
      scope,
      |_: &mut v8::PinScope,
       _: v8::FunctionCallbackArguments,
       _: v8::ReturnValue<v8::Value>| {
        CALL_COUNT.fetch_add(1, Ordering::SeqCst);
      },
    )
    .unwrap();
    scope.enqueue_microtask(function);

    // Flushes the microtasks queue unless the policy is set to explicit.
    let _ = eval(scope, "").unwrap();

    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 0);
    scope.perform_microtask_checkpoint();
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);

    scope.set_microtasks_policy(v8::MicrotasksPolicy::Auto);
    assert_eq!(scope.get_microtasks_policy(), v8::MicrotasksPolicy::Auto);
    scope.enqueue_microtask(function);

    let _ = eval(scope, "").unwrap();

    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 2);
  }
}

#[test]
fn isolate_groups() {
  let _setup_guard = setup::parallel_test();

  // The default group always exists, and is equal to itself.
  let default_group = v8::IsolateGroup::get_default();
  assert_eq!(default_group, v8::IsolateGroup::default());
  assert_eq!(default_group, default_group.clone());

  // An isolate created without naming a group lands in the default one.
  {
    let isolate = v8::Isolate::new(Default::default());
    assert_eq!(isolate.get_group(), default_group);
  }

  {
    let isolate =
      &mut v8::Isolate::new_with_group(&default_group, Default::default());
    assert_eq!(isolate.get_group(), default_group);
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let result = eval(scope, "1 + 1").unwrap().int32_value(scope).unwrap();
    assert_eq!(result, 2);
  }

  if !v8::IsolateGroup::can_create_new_groups() {
    // Multiple groups need pointer compression in multi-cage mode, which is not
    // how this crate's published builds are configured. Everything below is
    // skipped rather than failing, so the binding still gets exercised above.
    assert!(v8::IsolateGroup::try_create().is_none());
    eprintln!(
      "isolate_groups: skipping multi-group checks, V8 was built without \
       support for creating new isolate groups"
    );
    return;
  }

  let group1 = v8::IsolateGroup::create();
  let group2 = v8::IsolateGroup::create();
  assert_ne!(group1, group2);
  assert_ne!(group1, default_group);
  assert_eq!(group1, group1.clone());

  // The isolate acquires its own reference to the group, so the caller's
  // handle can be dropped while the isolate remains alive.
  {
    let group = v8::IsolateGroup::create();
    let isolate = &mut v8::Isolate::new_with_group(&group, Default::default());
    drop(group);
    let isolate_group = isolate.get_group();
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let result = eval(scope, "1 + 1").unwrap().int32_value(scope).unwrap();
    assert_eq!(result, 2);
    drop(isolate_group);
  }

  // Two isolates asked for the same group land in the same group, and isolates
  // in distinct groups run independently on their own threads.
  fn run_in_group(group: v8::IsolateGroup) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
      for _ in 0..2 {
        let isolate =
          &mut v8::Isolate::new_with_group(&group, Default::default());
        // Both iterations ask for the same group and get it, so this is what
        // establishes that `new_with_group` honours its argument rather than
        // quietly falling back to the default group.
        assert_eq!(isolate.get_group(), group);
        v8::scope!(let scope, isolate);
        let context = v8::Context::new(scope, Default::default());
        let scope = &mut v8::ContextScope::new(scope, context);
        let result = eval(scope, "1 + 1").unwrap().int32_value(scope).unwrap();
        assert_eq!(result, 2);
      }
    })
  }

  let threads = [
    run_in_group(default_group.clone()),
    run_in_group(group1.clone()),
    run_in_group(group2.clone()),
  ];
  for thread in threads {
    thread.join().unwrap();
  }

  // Dropping our references is safe while the groups' isolates are long gone.
  drop((group1, group2, default_group));
}

#[test]
#[should_panic(
  expected = "v8::OwnedIsolate instances must be dropped in the reverse order of creation. They are entered upon creation and exited upon being dropped."
)]
fn isolate_drop_order() {
  let _setup_guard = setup::parallel_test();

  let isolate1 = v8::Isolate::new(Default::default());
  let isolate2 = v8::Isolate::new(Default::default());
  drop(isolate1);
  drop(isolate2);
}

#[test]
fn handles_from_isolate() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  let _ = v8::null(isolate);
  let _ = v8::undefined(isolate);
  let _ = v8::Boolean::new(isolate, true);
}

#[test]
fn data_view() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let ab = v8::ArrayBuffer::new(scope, 42);

    let dv = v8::DataView::new(scope, ab, 0, 42);
    assert!(dv.is_data_view());
  }
}

#[test]
#[cfg(not(feature = "v8_enable_sandbox"))]
fn array_buffer() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let ab = v8::ArrayBuffer::new(scope, 42);
    assert_eq!(42, ab.byte_length());
    assert!(!ab.was_detached());
    assert!(ab.is_detachable());

    assert!(ab.detach(None).unwrap());
    assert_eq!(0, ab.byte_length());
    assert!(ab.was_detached());
    assert!(ab.detach(None).unwrap()); // Calling it twice should be a no-op.

    // detecting if it was detached on a zero-length ArrayBuffer should work
    let empty_ab = v8::ArrayBuffer::new(scope, 0);
    assert!(!empty_ab.was_detached());
    assert!(empty_ab.detach(None).unwrap());
    assert!(empty_ab.was_detached());

    let bs = v8::ArrayBuffer::new_backing_store(scope, 84);
    assert_eq!(84, bs.byte_length());
    assert!(!bs.is_shared());

    // SAFETY: Manually deallocating memory once V8 calls the
    // deleter callback.
    unsafe extern "C" fn backing_store_deleter_callback(
      data: *mut c_void,
      byte_length: usize,
      deleter_data: *mut c_void,
    ) {
      let slice =
        unsafe { std::slice::from_raw_parts(data as *const u8, byte_length) };
      assert_eq!(slice, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
      assert_eq!(byte_length, 10);
      assert_eq!(deleter_data, std::ptr::null_mut());
      let layout = std::alloc::Layout::new::<[u8; 10]>();
      unsafe { std::alloc::dealloc(data as *mut u8, layout) };
    }

    // SAFETY: Manually allocating memory so that it will be only
    // deleted when V8 calls deleter callback.
    let data = unsafe {
      let layout = std::alloc::Layout::new::<[u8; 10]>();
      let ptr = std::alloc::alloc(layout);
      (ptr as *mut [u8; 10]).write([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
      ptr as *mut c_void
    };
    let unique_bs = unsafe {
      v8::ArrayBuffer::new_backing_store_from_ptr(
        data,
        10,
        backing_store_deleter_callback,
        std::ptr::null_mut(),
      )
    };
    assert_eq!(10, unique_bs.byte_length());
    assert!(!unique_bs.is_shared());
    assert_eq!(unique_bs[0].get(), 0);
    assert_eq!(unique_bs[9].get(), 9);

    // From Box<[u8]>
    let data: Box<[u8]> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9].into_boxed_slice();
    let unique_bs = v8::ArrayBuffer::new_backing_store_from_boxed_slice(data);
    assert_eq!(10, unique_bs.byte_length());
    assert!(!unique_bs.is_shared());
    assert_eq!(unique_bs[0].get(), 0);
    assert_eq!(unique_bs[9].get(), 9);

    let shared_bs_1 = unique_bs.make_shared();
    assert_eq!(10, shared_bs_1.byte_length());
    assert!(!shared_bs_1.is_shared());
    assert_eq!(shared_bs_1[0].get(), 0);
    assert_eq!(shared_bs_1[9].get(), 9);

    let ab = v8::ArrayBuffer::with_backing_store(scope, &shared_bs_1);
    let shared_bs_2 = ab.get_backing_store();
    assert_eq!(10, shared_bs_2.byte_length());
    assert_eq!(shared_bs_2[0].get(), 0);
    assert_eq!(shared_bs_2[9].get(), 9);

    // From Vec<u8>
    let data = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    let unique_bs = v8::ArrayBuffer::new_backing_store_from_vec(data);
    assert_eq!(10, unique_bs.byte_length());
    assert!(!unique_bs.is_shared());
    assert_eq!(unique_bs[0].get(), 0);
    assert_eq!(unique_bs[9].get(), 9);

    let shared_bs_1 = unique_bs.make_shared();
    assert_eq!(10, shared_bs_1.byte_length());
    assert!(!shared_bs_1.is_shared());
    assert_eq!(shared_bs_1[0].get(), 0);
    assert_eq!(shared_bs_1[9].get(), 9);

    let ab = v8::ArrayBuffer::with_backing_store(scope, &shared_bs_1);
    let shared_bs_2 = ab.get_backing_store();
    assert_eq!(10, shared_bs_2.byte_length());
    assert_eq!(shared_bs_2[0].get(), 0);
    assert_eq!(shared_bs_2[9].get(), 9);

    // Empty
    let ab = v8::ArrayBuffer::new(scope, 0);
    assert_eq!(0, ab.byte_length());
    assert!(!ab.get_backing_store().is_shared());

    // Empty but from vec
    let ab = v8::ArrayBuffer::with_backing_store(
      scope,
      &v8::ArrayBuffer::new_backing_store_from_bytes(Vec::<u8>::new())
        .make_shared(),
    );
    assert_eq!(0, ab.byte_length());
    assert!(!ab.get_backing_store().is_shared());

    // Empty but from vec with a huge capacity
    let mut v: Vec<u8> = Vec::with_capacity(10_000_000);
    v.extend_from_slice(&[1, 2, 3, 4]);
    let ab = v8::ArrayBuffer::with_backing_store(
      scope,
      &v8::ArrayBuffer::new_backing_store_from_bytes(v).make_shared(),
    );
    // Allocate a completely unused buffer overtop of the old allocation
    let mut v2: Vec<u8> = Vec::with_capacity(10_000_000);
    v2.extend_from_slice(&[10, 20, 30, 40]);
    // Make sure the the arraybuffer didn't get stomped
    assert_eq!(4, ab.byte_length());
    assert_eq!(1, ab.get_backing_store()[0].get());
    assert_eq!(2, ab.get_backing_store()[1].get());
    assert_eq!(3, ab.get_backing_store()[2].get());
    assert_eq!(4, ab.get_backing_store()[3].get());
    assert!(!ab.get_backing_store().is_shared());
    drop(v2);

    // From a bytes::BytesMut
    let mut data = bytes::BytesMut::new();
    data.extend_from_slice(&[100; 16]);
    data[0] = 1;
    let unique_bs =
      v8::ArrayBuffer::new_backing_store_from_bytes(Box::new(data));
    assert_eq!(unique_bs.first().unwrap().get(), 1);
    assert_eq!(unique_bs.get(15).unwrap().get(), 100);

    let ab =
      v8::ArrayBuffer::with_backing_store(scope, &unique_bs.make_shared());
    assert_eq!(ab.byte_length(), 16);
    assert_eq!(ab.get_backing_store().first().unwrap().get(), 1);
  }
}

#[test]
fn backing_store_segfault() {
  let _setup_guard = setup::parallel_test();
  let array_buffer_allocator = v8::new_default_allocator().make_shared();
  let shared_bs = {
    array_buffer_allocator.assert_use_count_eq(1);
    let params = v8::Isolate::create_params()
      .array_buffer_allocator(array_buffer_allocator.clone());
    array_buffer_allocator.assert_use_count_eq(2);
    let isolate = &mut v8::Isolate::new(params);
    array_buffer_allocator.assert_use_count_eq(2);
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let ab = v8::ArrayBuffer::new(scope, 10);
    let shared_bs = ab.get_backing_store();
    array_buffer_allocator.assert_use_count_eq(3);
    shared_bs
  };
  shared_bs.assert_use_count_eq(1);
  array_buffer_allocator.assert_use_count_eq(2);
  drop(array_buffer_allocator);
  drop(shared_bs); // Error occurred here.
}

#[test]
fn resizable_backing_store_deref() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let code = v8::String::new(
    scope,
    "globalThis.rab = new ArrayBuffer(1 << 20, { maxByteLength: 1 << 20 }); rab",
  )
  .unwrap();
  let v = v8::Script::compile(scope, code, None)
    .unwrap()
    .run(scope)
    .unwrap();
  let ab: v8::Local<v8::ArrayBuffer> = v.try_into().unwrap();
  let bs = ab.get_backing_store();
  assert!(bs.is_resizable_by_user_javascript());
  assert_eq!(bs.byte_length(), 1 << 20);

  // Deref must not hand out a slice that can be invalidated by JS resize().
  let slice: &[std::cell::Cell<u8>] = &bs;
  assert!(slice.is_empty());

  // as_slice_unchecked exposes the current length when no JS runs during the borrow.
  {
    let unchecked = unsafe { bs.as_slice_unchecked() };
    assert_eq!(unchecked.len(), 1 << 20);
    unchecked[0].set(42);
  }

  let shrink = v8::String::new(scope, "rab.resize(0)").unwrap();
  v8::Script::compile(scope, shrink, None)
    .unwrap()
    .run(scope)
    .unwrap();
  assert_eq!(bs.byte_length(), 0);
  assert!(slice.is_empty());
}

#[test]
fn growable_shared_backing_store_deref() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let code = v8::String::new(
    scope,
    "globalThis.gsab = new SharedArrayBuffer(16, { maxByteLength: 1 << 20 }); gsab",
  )
  .unwrap();
  let v = v8::Script::compile(scope, code, None)
    .unwrap()
    .run(scope)
    .unwrap();
  let sab: v8::Local<v8::SharedArrayBuffer> = v.try_into().unwrap();
  let bs = sab.get_backing_store();
  assert!(bs.is_shared());
  assert!(bs.is_resizable_by_user_javascript());

  // Growable SABs never shrink, so deref still exposes the current length.
  let slice: &[std::cell::Cell<u8>] = &bs;
  assert_eq!(slice.len(), 16);
  slice[15].set(7);

  let grow = v8::String::new(scope, "gsab.grow(1 << 20)").unwrap();
  v8::Script::compile(scope, grow, None)
    .unwrap()
    .run(scope)
    .unwrap();
  assert_eq!(slice[15].get(), 7);
}

#[test]
fn shared_array_buffer_allocator() {
  // v8 sandbox requires Platform to be initialized even for default allocator
  let _setup_guard = setup::parallel_test();

  let alloc1 = v8::new_default_allocator().make_shared();
  alloc1.assert_use_count_eq(1);

  let alloc2 = alloc1.clone();
  alloc1.assert_use_count_eq(2);
  alloc2.assert_use_count_eq(2);

  let mut alloc2 = v8::SharedPtr::from(alloc2);
  alloc1.assert_use_count_eq(2);
  alloc2.assert_use_count_eq(2);

  drop(alloc1);
  alloc2.assert_use_count_eq(1);

  alloc2.take();
  alloc2.assert_use_count_eq(0);
}

#[test]
fn array_buffer_with_shared_backing_store() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let ab1 = v8::ArrayBuffer::new(scope, 42);
    assert_eq!(42, ab1.byte_length());

    let bs1 = ab1.get_backing_store();
    assert_eq!(ab1.byte_length(), bs1.byte_length());
    bs1.assert_use_count_eq(2);

    let bs2 = ab1.get_backing_store();
    assert_eq!(ab1.byte_length(), bs2.byte_length());
    bs1.assert_use_count_eq(3);
    bs2.assert_use_count_eq(3);

    let bs3 = ab1.get_backing_store();
    assert_eq!(ab1.byte_length(), bs3.byte_length());
    bs1.assert_use_count_eq(4);
    bs2.assert_use_count_eq(4);
    bs3.assert_use_count_eq(4);

    drop(bs2);
    bs1.assert_use_count_eq(3);
    bs3.assert_use_count_eq(3);

    drop(bs1);
    bs3.assert_use_count_eq(2);

    let ab2 = v8::ArrayBuffer::with_backing_store(scope, &bs3);
    assert_eq!(ab1.byte_length(), ab2.byte_length());
    bs3.assert_use_count_eq(3);

    let bs4 = ab2.get_backing_store();
    assert_eq!(ab1.byte_length(), bs4.byte_length());
    bs3.assert_use_count_eq(4);
    bs4.assert_use_count_eq(4);

    let bs5 = bs4.clone();
    bs3.assert_use_count_eq(5);
    bs4.assert_use_count_eq(5);
    bs5.assert_use_count_eq(5);

    drop(bs3);
    bs4.assert_use_count_eq(4);
    bs5.assert_use_count_eq(4);

    drop(bs4);
    bs5.assert_use_count_eq(3);
  }
}

#[test]
fn deref_empty_backing_store() {
  // Test that the slice that results from derefing a backing store is not
  // backed by a null pointer, since that would be UB.

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  let backing_store = v8::ArrayBuffer::new_backing_store(isolate, 0);
  let slice: &[std::cell::Cell<u8>] = &backing_store;
  assert!(!std::hint::black_box(slice.as_ptr()).is_null());
}

fn eval<'s>(
  scope: &mut v8::PinScope<'s, '_>,
  code: &str,
) -> Option<v8::Local<'s, v8::Value>> {
  let scope = pin!(v8::EscapableHandleScope::new(scope));
  let scope = &mut scope.init();
  let source = v8::String::new(scope, code).unwrap();
  let script = v8::Script::compile(scope, source, None).unwrap();
  let r = script.run(scope);
  r.map(|v| scope.escape(v))
}

#[test]
fn try_catch() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let mut scope = v8::ContextScope::new(scope, context);
    {
      // Error thrown - should be caught.
      v8::tc_scope!(let tc, &mut scope);

      let result = eval(tc, "throw new Error('foo')");
      assert!(result.is_none());
      assert!(tc.has_caught());
      assert!(tc.exception().is_some());
      assert!(tc.stack_trace().is_some());
      assert!(tc.message().is_some());
      assert_eq!(
        tc.message().unwrap().get(tc).to_rust_string_lossy(tc),
        "Uncaught Error: foo"
      );
    };
    {
      // No error thrown.
      v8::tc_scope!(let tc, &mut scope);

      let result = eval(tc, "1 + 1");
      assert!(result.is_some());
      assert!(!tc.has_caught());
      assert!(tc.exception().is_none());
      assert!(tc.stack_trace().is_none());
      assert!(tc.message().is_none());
      assert!(tc.rethrow().is_none());
    };
    {
      // Rethrow and reset.
      v8::tc_scope!(let tc1, &mut scope);

      {
        v8::tc_scope!(let tc2, tc1);

        eval(tc2, "throw 'bar'");
        assert!(tc2.has_caught());
        assert!(tc2.rethrow().is_some());
        tc2.reset();
        // Reset does not clear exception on rethrow.
        // https://chromium-review.googlesource.com/c/v8/v8/+/5050065
        assert!(tc2.has_caught());
      }
      assert!(tc1.has_caught());
    };
  }
}

#[test]
fn try_catch_caught_lifetime() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  let (caught_exc, caught_msg) = {
    v8::tc_scope!(let tc, scope);

    // Throw exception.
    let msg = v8::String::new(tc, "DANG!").unwrap();
    let exc = v8::Exception::type_error(tc, msg);
    tc.throw_exception(exc);
    // Catch exception.
    let caught_exc = tc.exception().unwrap();
    let caught_msg = tc.message().unwrap();
    // Move `caught_exc` and `caught_msg` out of the extent of the TryCatch,
    // but still within the extent of the enclosing HandleScope.
    (caught_exc, caught_msg)
  };
  // This should not crash.
  assert!(caught_exc.to_rust_string_lossy(scope).contains("DANG"));
  assert!(
    caught_msg
      .get(scope)
      .to_rust_string_lossy(scope)
      .contains("DANG")
  );
}

#[test]
fn throw_exception() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    {
      v8::tc_scope!(let tc, scope);

      let exception = v8::String::new(tc, "boom").unwrap();
      tc.throw_exception(exception.into());
      assert!(tc.has_caught());
      assert!(
        tc.exception()
          .unwrap()
          .strict_equals(v8::String::new(tc, "boom").unwrap().into())
      );
    };
  }
}

#[test]
fn isolate_termination_methods() {
  let _setup_guard = setup::parallel_test();
  let isolate = v8::Isolate::new(Default::default());
  let handle = isolate.thread_safe_handle();
  drop(isolate);
  assert!(!handle.terminate_execution());
  assert!(!handle.cancel_terminate_execution());
  assert!(!handle.is_execution_terminating());
  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
  extern "C" fn callback(
    _isolate: v8::UnsafeRawIsolatePtr,
    data: *mut std::ffi::c_void,
  ) {
    assert_eq!(data, std::ptr::null_mut());
    CALL_COUNT.fetch_add(1, Ordering::SeqCst);
  }
  assert!(!handle.request_interrupt(callback, std::ptr::null_mut()));
  assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 0);
}

#[test]
fn thread_safe_handle_drop_after_isolate() {
  let _setup_guard = setup::parallel_test();
  let isolate = v8::Isolate::new(Default::default());
  let handle = isolate.thread_safe_handle();
  // We can call it twice.
  let handle_ = isolate.thread_safe_handle();
  // Check that handle is Send and Sync.
  fn f<S: Send + Sync>(_: S) {}
  f(handle_);
  // All methods on IsolateHandle should return false after the isolate is
  // dropped.
  drop(isolate);
  assert!(!handle.terminate_execution());
  assert!(!handle.cancel_terminate_execution());
  assert!(!handle.is_execution_terminating());
  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
  extern "C" fn callback(
    _isolate: v8::UnsafeRawIsolatePtr,
    data: *mut std::ffi::c_void,
  ) {
    assert_eq!(data, std::ptr::null_mut());
    CALL_COUNT.fetch_add(1, Ordering::SeqCst);
  }
  assert!(!handle.request_interrupt(callback, std::ptr::null_mut()));
  assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 0);
}

// QEMU doesn't like when we spawn threads
// This works just fine on real hardware
#[cfg(not(target_os = "android"))]
#[test]
fn terminate_execution() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  let (tx, rx) = std::sync::mpsc::channel::<bool>();
  let handle = isolate.thread_safe_handle();

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let t = std::thread::spawn(move || {
    // allow deno to boot and run
    std::thread::sleep(std::time::Duration::from_millis(300));
    handle.terminate_execution();
    // allow shutdown
    std::thread::sleep(std::time::Duration::from_millis(200));
    // unless reported otherwise the test should fail after this point
    tx.send(false).ok();
  });

  // Run an infinite loop, which should be terminated.
  let source = v8::String::new(scope, "for(;;) {}").unwrap();
  let r = v8::Script::compile(scope, source, None);
  let script = r.unwrap();
  let result = script.run(scope);
  assert!(result.is_none());
  // TODO assert_eq!(e.to_string(), "Uncaught Error: execution terminated")
  let msg = rx.recv().expect("execution should be terminated");
  assert!(!msg);
  // Make sure the isolate unusable again.
  eval(scope, "1+1").expect("execution should be possible again");
  t.join().expect("join t");
}

// TODO(ry) This test should use threads
#[test]
fn request_interrupt_small_scripts() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  let handle = isolate.thread_safe_handle();
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    scope.set_slot::<String>("hello".into());

    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn callback(
      isolate: v8::UnsafeRawIsolatePtr,
      data: *mut std::ffi::c_void,
    ) {
      let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr(&isolate) };
      assert_eq!(isolate.get_slot::<String>(), Some(&"hello".into()));
      assert_eq!(data, std::ptr::null_mut());
      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    }
    handle.request_interrupt(callback, std::ptr::null_mut());
    eval(scope, "(function(x){return x;})(1);");
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
  }
}

#[test]
fn add_message_listener() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  isolate.set_capture_stack_trace_for_uncaught_exceptions(true, 32);

  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

  extern "C" fn check_message_0<'s>(
    message: v8::Local<'s, v8::Message>,
    _exception: v8::Local<'s, v8::Value>,
  ) {
    let scope = pin!(unsafe { v8::CallbackScope::new(message) });
    let scope = &mut scope.init();
    v8::scope!(let scope, scope);

    let message_str = message.get(scope);
    assert_eq!(message_str.to_rust_string_lossy(scope), "Uncaught foo");
    assert_eq!(Some(1), message.get_line_number(scope));
    assert!(message.get_script_resource_name(scope).is_some());
    assert!(message.get_source_line(scope).is_some());
    assert_eq!(message.get_start_position(), 0);
    assert_eq!(message.get_end_position(), 1);
    assert_eq!(message.get_wasm_function_index(), -1);
    assert!(message.error_level() >= 0);
    assert_eq!(message.get_start_column(), 0);
    assert_eq!(message.get_end_column(), 1);
    assert!(!message.is_shared_cross_origin());
    assert!(!message.is_opaque());
    let stack_trace = message.get_stack_trace(scope).unwrap();
    assert_eq!(1, stack_trace.get_frame_count());
    let frame = stack_trace.get_frame(scope, 0).unwrap();
    assert_eq!(1, frame.get_line_number());
    assert_eq!(1, frame.get_column());
    // Note: V8 flags like --expose_externalize_string and --expose_gc install
    // scripts of their own and therefore affect the script id that we get.
    assert_eq!(4, frame.get_script_id());
    assert!(frame.get_script_name(scope).is_none());
    assert!(frame.get_script_name_or_source_url(scope).is_none());
    assert_eq!(
      frame.get_script_source(scope).unwrap(),
      v8::String::new(scope, SOURCE).unwrap()
    );
    assert!(frame.get_script_source_mapping_url(scope).is_none());
    assert!(frame.get_function_name(scope).is_none());
    assert!(!frame.is_eval());
    assert!(!frame.is_constructor());
    assert!(!frame.is_wasm());
    assert!(frame.is_user_javascript());
    CALL_COUNT.fetch_add(1, Ordering::SeqCst);
  }
  isolate.add_message_listener(check_message_0);

  const SOURCE: &str = "throw 'foo'";

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = v8::String::new(scope, SOURCE).unwrap();
    let script = v8::Script::compile(scope, source, None).unwrap();
    assert!(script.run(scope).is_none());
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
  }
}

fn unexpected_module_resolve_callback<'s>(
  _context: v8::Local<'s, v8::Context>,
  _specifier: v8::Local<'s, v8::String>,
  _import_attributes: v8::Local<'s, v8::FixedArray>,
  _referrer: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
  unreachable!()
}

#[test]
fn set_host_initialize_import_meta_object_callback() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

  extern "C" fn callback(
    context: v8::Local<v8::Context>,
    _module: v8::Local<v8::Module>,
    meta: v8::Local<v8::Object>,
  ) {
    CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    v8::callback_scope!(unsafe scope, context);
    v8::scope!(let scope, scope);

    let key = v8::String::new(scope, "foo").unwrap();
    let value = v8::String::new(scope, "bar").unwrap();
    meta.create_data_property(scope, key.into(), value.into());
  }
  isolate.set_host_initialize_import_meta_object_callback(callback);

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let mut source = mock_source(
      scope,
      "google.com",
      "if (import.meta.foo != 'bar') throw 'bad'",
    );
    let module =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    let result =
      module.instantiate_module(scope, unexpected_module_resolve_callback);
    assert!(result.is_some());
    module.evaluate(scope).unwrap();
    assert_eq!(v8::ModuleStatus::Evaluated, module.get_status());
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
  }
}

#[test]
fn script_compile_and_run() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = v8::String::new(scope, "'Hello ' + 13 + 'th planet'").unwrap();
    let script = v8::Script::compile(scope, source, None).unwrap();
    source.to_rust_string_lossy(scope);
    let result = script.run(scope).unwrap();
    assert_eq!(result.to_rust_string_lossy(scope), "Hello 13th planet");
  }
}

#[test]
fn script_origin() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let resource_name = v8::String::new(scope, "foo.js").unwrap();
    let resource_line_offset = 4;
    let resource_column_offset = 5;
    let resource_is_shared_cross_origin = true;
    let script_id = 123;
    let source_map_url = v8::String::new(scope, "source_map_url").unwrap();
    let resource_is_opaque = true;
    let is_wasm = false;
    let is_module = false;

    let script_origin = v8::ScriptOrigin::new(
      scope,
      resource_name.into(),
      resource_line_offset,
      resource_column_offset,
      resource_is_shared_cross_origin,
      script_id,
      Some(source_map_url.into()),
      resource_is_opaque,
      is_wasm,
      is_module,
      None,
    );

    let source = v8::String::new(scope, "1+2").unwrap();
    let script =
      v8::Script::compile(scope, source, Some(&script_origin)).unwrap();
    source.to_rust_string_lossy(scope);
    let _result = script.run(scope).unwrap();
  }
}

#[test]
fn get_version() {
  assert_eq!(v8::V8::get_version(), v8::VERSION_STRING);
  assert!(v8::V8::get_version().len() > 3);
}

#[test]
fn set_flags_from_command_line() {
  let r = v8::V8::set_flags_from_command_line(vec![
    "binaryname".to_string(),
    "--log-colour".to_string(),
    "--should-be-ignored".to_string(),
  ]);
  assert_eq!(
    r,
    vec!["binaryname".to_string(), "--should-be-ignored".to_string()]
  );
}

#[test]
fn inspector_string_view() {
  let chars = b"Hello world!";
  let view = v8::inspector::StringView::from(&chars[..]);

  assert_eq!(chars.len(), view.into_iter().len());
  assert_eq!(chars.len(), view.len());
  for (c1, c2) in chars.iter().copied().map(u16::from).zip(view) {
    assert_eq!(c1, c2);
  }
}

#[test]
fn inspector_string_buffer() {
  let chars = b"Hello Venus!";
  let mut buf = {
    let src_view = v8::inspector::StringView::from(&chars[..]);
    v8::inspector::StringBuffer::create(src_view)
  };
  let view = buf.as_mut().unwrap().string();

  assert_eq!(chars.len(), view.into_iter().len());
  assert_eq!(chars.len(), view.len());
  for (c1, c2) in chars.iter().copied().map(u16::from).zip(view) {
    assert_eq!(c1, c2);
  }
}

#[test]
fn test_primitives() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let null = v8::null(scope);
    assert!(!null.is_undefined());
    assert!(null.is_null());
    assert!(null.is_null_or_undefined());

    let undefined = v8::undefined(scope);
    assert!(undefined.is_undefined());
    assert!(!undefined.is_null());
    assert!(undefined.is_null_or_undefined());

    let true_ = v8::Boolean::new(scope, true);
    assert!(true_.is_true());
    assert!(!true_.is_undefined());
    assert!(!true_.is_null());
    assert!(!true_.is_null_or_undefined());

    let false_ = v8::Boolean::new(scope, false);
    assert!(false_.is_false());
    assert!(!false_.is_undefined());
    assert!(!false_.is_null());
    assert!(!false_.is_null_or_undefined());
  }
}

#[test]
fn exception() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let msg_in = v8::String::new(scope, "This is a test error").unwrap();
  let _exception = v8::Exception::error(scope, msg_in);
  let _exception = v8::Exception::range_error(scope, msg_in);
  let _exception = v8::Exception::reference_error(scope, msg_in);
  let _exception = v8::Exception::syntax_error(scope, msg_in);
  let exception = v8::Exception::type_error(scope, msg_in);

  let actual_msg_out =
    v8::Exception::create_message(scope, exception).get(scope);
  let expected_msg_out =
    v8::String::new(scope, "Uncaught TypeError: This is a test error").unwrap();
  assert!(actual_msg_out.strict_equals(expected_msg_out.into()));
  assert!(v8::Exception::get_stack_trace(scope, exception).is_none());
  assert!(
    v8::Exception::capture_stack_trace(
      scope.get_current_context(),
      exception.try_into().unwrap()
    )
    .is_some()
  );
}

#[test]
fn create_message_argument_lifetimes() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    let create_message = v8::Function::new(
      scope,
      |scope: &mut v8::PinScope,
       args: v8::FunctionCallbackArguments,
       mut rv: v8::ReturnValue<v8::Value>| {
        let message = v8::Exception::create_message(scope, args.get(0));
        let message_str = message.get(scope);
        rv.set(message_str.into());
      },
    )
    .unwrap();
    let receiver = context.global(scope);
    let message_str = v8::String::new(scope, "mishap").unwrap();
    let exception = v8::Exception::type_error(scope, message_str);
    let actual = create_message
      .call(scope, receiver.into(), &[exception])
      .unwrap();
    let expected =
      v8::String::new(scope, "Uncaught TypeError: mishap").unwrap();
    assert!(actual.strict_equals(expected.into()));
  }
}

#[test]
fn json() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let json_string = v8::String::new(scope, "{\"a\": 1, \"b\": 2}").unwrap();
    let maybe_value = v8::json::parse(scope, json_string);
    assert!(maybe_value.is_some());
    let value = maybe_value.unwrap();
    let maybe_stringified = v8::json::stringify(scope, value);
    assert!(maybe_stringified.is_some());
    let stringified = maybe_stringified.unwrap();
    let rust_str = stringified.to_rust_string_lossy(scope);
    assert_eq!("{\"a\":1,\"b\":2}".to_string(), rust_str);
  }
}

#[test]
fn no_internal_field() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let object = v8::Object::new(scope);
    let value = v8::Integer::new(scope, 42).into();
    assert_eq!(0, object.internal_field_count());
    for index in &[0, 1, 1337] {
      assert!(object.get_internal_field(scope, *index).is_none());
      assert!(!object.set_internal_field(*index, value));
      assert!(object.get_internal_field(scope, *index).is_none());
    }
  }
}

#[test]
fn object_template() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let object_templ = v8::ObjectTemplate::new(scope);
    let function_templ = v8::FunctionTemplate::new(scope, fortytwo_callback);
    let name = v8::String::new(scope, "f").unwrap();
    let attr = v8::PropertyAttribute::READ_ONLY
      | v8::PropertyAttribute::DONT_ENUM
      | v8::PropertyAttribute::DONT_DELETE;
    object_templ.set_internal_field_count(1);
    object_templ.set_with_attr(name.into(), function_templ.into(), attr);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let object = object_templ.new_instance(scope).unwrap();
    assert!(!object.is_null_or_undefined());
    assert_eq!(1, object.internal_field_count());

    let data = object.get_internal_field(scope, 0).unwrap();
    assert!(data.is_value());
    let value: v8::Local<v8::Value> = data.try_into().unwrap();
    assert!(value.is_undefined());

    let fortytwo: v8::Local<'_, v8::Value> = v8::Integer::new(scope, 42).into();
    assert!(object.set_internal_field(0, fortytwo.into()));
    let data = object.get_internal_field(scope, 0).unwrap();
    assert!(data.is_value());
    let value: v8::Local<v8::Value> = data.try_into().unwrap();
    assert!(value.same_value(fortytwo));

    let name = v8::String::new(scope, "g").unwrap();
    context.global(scope).define_own_property(
      scope,
      name.into(),
      object.into(),
      v8::PropertyAttribute::DONT_ENUM,
    );
    let source = r#"
      {
        const d = Object.getOwnPropertyDescriptor(globalThis, "g");
        [d.configurable, d.enumerable, d.writable].toString()
      }
    "#;
    let actual = eval(scope, source).unwrap();
    let expected = v8::String::new(scope, "true,false,true").unwrap();
    assert!(expected.strict_equals(actual));
    let actual = eval(scope, "g.f()").unwrap();
    let expected = v8::Integer::new(scope, 42);
    assert!(expected.strict_equals(actual));
    let source = r#"
      {
        const d = Object.getOwnPropertyDescriptor(g, "f");
        [d.configurable, d.enumerable, d.writable].toString()
      }
    "#;
    let actual = eval(scope, source).unwrap();
    let expected = v8::String::new(scope, "false,false,false").unwrap();
    assert!(expected.strict_equals(actual));
  }
}

#[test]
fn object_template_from_function_template() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let function_templ = v8::FunctionTemplate::new(scope, fortytwo_callback);
    let expected_class_name = v8::String::new(scope, "fortytwo").unwrap();
    function_templ.set_class_name(expected_class_name);
    let object_templ =
      v8::ObjectTemplate::new_from_template(scope, function_templ);
    assert_eq!(0, object_templ.internal_field_count());
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let object = object_templ.new_instance(scope).unwrap();
    assert!(!object.is_null_or_undefined());
    let name = v8::String::new(scope, "g").unwrap();
    context.global(scope).set(scope, name.into(), object.into());
    let actual_class_name = eval(scope, "g.constructor.name").unwrap();
    assert!(expected_class_name.strict_equals(actual_class_name));
  }
}

#[test]
fn object_template_immutable_proto() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let object_templ = v8::ObjectTemplate::new(scope);
    object_templ.set_immutable_proto();
    let context = v8::Context::new(
      scope,
      v8::ContextOptions {
        global_template: Some(object_templ),
        ..Default::default()
      },
    );
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = r#"
      {
        let r = 0;

        try {
          Object.setPrototypeOf(globalThis, {});
        } catch {
          r = 42;
        }

        String(r);
      }
    "#;
    let actual = eval(scope, source).unwrap();
    let expected = v8::String::new(scope, "42").unwrap();

    assert!(actual == expected);
  }
}

#[test]
fn function_template_signature() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let templ0 = v8::FunctionTemplate::new(scope, fortytwo_callback);
    let signature = v8::Signature::new(scope, templ0);
    let templ1 = v8::FunctionTemplate::builder(fortytwo_callback)
      .signature(signature)
      .build(scope);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    v8::tc_scope!(let scope, scope);

    let global = context.global(scope);

    let name = v8::String::new(scope, "C").unwrap();
    let value = templ0.get_function(scope).unwrap();
    global.set(scope, name.into(), value.into()).unwrap();

    let name = v8::String::new(scope, "f").unwrap();
    let value = templ1.get_function(scope).unwrap();
    global.set(scope, name.into(), value.into()).unwrap();

    assert!(eval(scope, "f.call(new C)").is_some());
    assert!(eval(scope, "f.call(new Object)").is_none());
    assert!(scope.has_caught());
    assert!(
      scope
        .exception()
        .unwrap()
        .to_rust_string_lossy(scope)
        .contains("Illegal invocation")
    );
  }
}

#[test]
fn function_template_prototype() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    v8::tc_scope!(let scope, scope);

    let function_templ = v8::FunctionTemplate::new(scope, fortytwo_callback);
    let prototype_templ = function_templ.prototype_template(scope);

    let amount_name = v8::String::new(scope, "amount").unwrap();
    let value = v8::Number::new(scope, 1.0);
    let second_value = v8::Number::new(scope, 2.0);
    let third_value = v8::Number::new(scope, 3.0);
    prototype_templ.set(amount_name.into(), value.into());

    let function = function_templ.get_function(scope).unwrap();
    function.new_instance(scope, &[]);

    let object1 = function.new_instance(scope, &[]).unwrap();
    assert!(!object1.is_null_or_undefined());
    let name = v8::String::new(scope, "ob1").unwrap();
    context
      .global(scope)
      .set(scope, name.into(), object1.into());

    let actual_amount =
      eval(scope, "ob1.amount").unwrap().to_number(scope).unwrap();
    dbg!("{}", actual_amount.number_value(scope).unwrap());
    assert!(value.eq(&actual_amount));

    let object2 = function.new_instance(scope, &[]).unwrap();
    assert!(!object2.is_null_or_undefined());
    let name = v8::String::new(scope, "ob2").unwrap();
    context
      .global(scope)
      .set(scope, name.into(), object2.into());

    let actual_amount =
      eval(scope, "ob2.amount").unwrap().to_number(scope).unwrap();
    dbg!("{}", actual_amount.number_value(scope).unwrap());
    assert!(value.eq(&actual_amount));

    eval(scope, "ob1.amount = 2").unwrap();

    let actual_amount =
      eval(scope, "ob1.amount").unwrap().to_number(scope).unwrap();
    dbg!("{}", actual_amount.number_value(scope).unwrap());
    assert!(second_value.eq(&actual_amount));

    // We need to get the prototype of the object to change it, it is not the same object as the prototype template!
    object2
      .get_prototype(scope)
      .unwrap()
      .to_object(scope)
      .unwrap()
      .set(scope, amount_name.into(), third_value.into());

    let actual_amount =
      eval(scope, "ob1.amount").unwrap().to_number(scope).unwrap();
    dbg!("{}", actual_amount.number_value(scope).unwrap());
    assert!(second_value.eq(&actual_amount));

    let actual_amount =
      eval(scope, "ob2.amount").unwrap().to_number(scope).unwrap();
    dbg!("{}", actual_amount.number_value(scope).unwrap());
    assert!(third_value.eq(&actual_amount));
  }
}

#[test]
fn function_template_intrinsic_data_property() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let function_templ = v8::FunctionTemplate::new(scope, fortytwo_callback);

    let prop_name = v8::String::new(scope, "prototype").unwrap();

    let intrinsic_error_prototype_interface_template =
      v8::FunctionTemplate::builder(fortytwo_callback)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);

    intrinsic_error_prototype_interface_template.set_intrinsic_data_property(
      prop_name.into(),
      v8::Intrinsic::ErrorPrototype,
      v8::PropertyAttribute::NONE,
    );
    function_templ.inherit(intrinsic_error_prototype_interface_template);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let function = function_templ.get_function(scope).unwrap();
    let object1 = function.new_instance(scope, &[]).unwrap();

    let error_prototype = {
      let message = v8::String::empty(scope);
      v8::Exception::error(scope, message)
        .to_object(scope)
        .unwrap()
        .get_prototype(scope)
        .unwrap()
    };

    let object1_prototype = object1.get_prototype(scope).unwrap();
    let object1_prototype_parent = object1_prototype
      .to_object(scope)
      .and_then(|o| o.get_prototype(scope))
      .unwrap();

    assert_eq!(object1_prototype_parent, error_prototype);
  }
}

#[test]
fn function_template_set_accessor_property() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    let getter = v8::FunctionTemplate::new(scope, fortytwo_callback);

    fn setter_callback(
      _scope: &mut v8::PinScope,
      _args: v8::FunctionCallbackArguments,
      _rv: v8::ReturnValue<v8::Value>,
    ) {
    }

    let setter = v8::FunctionTemplate::new(scope, setter_callback);

    fn constructor_callback(
      _scope: &mut v8::PinScope,
      _args: v8::FunctionCallbackArguments,
      _rv: v8::ReturnValue<v8::Value>,
    ) {
    }

    let tmpl = v8::FunctionTemplate::new(scope, constructor_callback);
    let class_name = v8::String::new(scope, "MyClass").unwrap();
    tmpl.set_class_name(class_name);

    // Getter
    let key1 = v8::String::new(scope, "key1").unwrap();
    tmpl.set_accessor_property(
      key1.into(),
      Some(getter),
      None,
      v8::PropertyAttribute::default(),
    );

    // Getter + setter
    let key2 = v8::String::new(scope, "key2").unwrap();
    tmpl.set_accessor_property(
      key2.into(),
      Some(getter),
      Some(setter),
      v8::PropertyAttribute::default(),
    );

    let name = v8::String::new(scope, "MyClass").unwrap();
    let constructor = tmpl.get_function(scope).unwrap();
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      constructor.into(),
    );

    let int = v8::Integer::new(scope, 42);
    assert!(
      eval(scope, "MyClass.key1")
        .unwrap()
        .strict_equals(int.into())
    );
    assert!(
      eval(scope, "MyClass.key2")
        .unwrap()
        .strict_equals(int.into())
    );
    eval(scope, "MyClass.key2 = 99");
  }
}

#[test]
fn instance_template_with_internal_field() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  pub fn constructor_callback(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut retval: v8::ReturnValue<v8::Value>,
  ) {
    let this = args.this();

    assert!(args.data().is_undefined());

    assert!(this.set_internal_field(0, v8::Integer::new(scope, 42).into()));
    retval.set(this.into());
  }

  let function_templ = v8::FunctionTemplate::new(scope, constructor_callback);
  let instance_templ = function_templ.instance_template(scope);
  instance_templ.set_internal_field_count(1);

  let name = v8::String::new(scope, "WithInternalField").unwrap();
  let val = function_templ.get_function(scope).unwrap();
  context.global(scope).set(scope, name.into(), val.into());

  let new_instance = eval(scope, "new WithInternalField()").unwrap();
  let internal_field_data = new_instance
    .to_object(scope)
    .unwrap()
    .get_internal_field(scope, 0)
    .unwrap();
  let internal_field: v8::Local<v8::Value> =
    internal_field_data.try_into().unwrap();
  assert_eq!(internal_field.integer_value(scope).unwrap(), 42);
}

#[test]
fn object_template_set_accessor() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    let getter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Value>| {
      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let internal_field = this
        .get_internal_field(scope, 0)
        .unwrap()
        .try_into()
        .unwrap();
      rv.set(internal_field);
    };

    let setter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  value: v8::Local<v8::Value>,
                  args: v8::PropertyCallbackArguments,
                  _rv: v8::ReturnValue<()>| {
      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      assert!(value.is_int32());
      assert!(this.set_internal_field(0, value.into()));
    };

    let getter_with_data =
      |scope: &mut v8::PinScope,
       key: v8::Local<v8::Name>,
       args: v8::PropertyCallbackArguments,
       mut rv: v8::ReturnValue<v8::Value>| {
        let this = args.holder();

        assert!(args.data().is_string());
        assert!(!args.should_throw_on_error());
        assert_eq!(args.data().to_rust_string_lossy(scope), "data");

        let expected_key = v8::String::new(scope, "key").unwrap();
        assert!(key.strict_equals(expected_key.into()));

        let internal_field = this
          .get_internal_field(scope, 0)
          .unwrap()
          .try_into()
          .unwrap();
        rv.set(internal_field);
      };

    let setter_with_data =
      |scope: &mut v8::PinScope,
       key: v8::Local<v8::Name>,
       value: v8::Local<v8::Value>,
       args: v8::PropertyCallbackArguments,
       _rv: v8::ReturnValue<()>| {
        let this = args.holder();

        assert!(args.data().is_string());
        assert!(!args.should_throw_on_error());
        assert_eq!(args.data().to_rust_string_lossy(scope), "data");

        let expected_key = v8::String::new(scope, "key").unwrap();
        assert!(key.strict_equals(expected_key.into()));

        assert!(value.is_int32());
        assert!(this.set_internal_field(0, value.into()));
      };

    let key = v8::String::new(scope, "key").unwrap();
    let name = v8::String::new(scope, "obj").unwrap();

    // Lone getter
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    templ.set_accessor(key.into(), getter);

    let obj = templ.new_instance(scope).unwrap();
    let int = v8::Integer::new(scope, 42);
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    assert!(eval(scope, "obj.key").unwrap().strict_equals(int.into()));

    // Getter + setter
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    templ.set_accessor_with_setter(key.into(), getter, setter);

    let obj = templ.new_instance(scope).unwrap();
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    let new_int = v8::Integer::new(scope, 9);
    eval(scope, "obj.key = 9");
    let internal_field: v8::Local<v8::Value> = obj
      .get_internal_field(scope, 0)
      .unwrap()
      .try_into()
      .unwrap();
    assert!(internal_field.strict_equals(new_int.into()));
    // Falls back on standard setter
    assert!(eval(scope, "obj.key2 = null; obj.key2").unwrap().is_null());

    // Getter + setter + data

    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    let data = v8::String::new(scope, "data").unwrap();
    templ.set_accessor_with_configuration(
      key.into(),
      AccessorConfiguration::new(getter_with_data)
        .setter(setter_with_data)
        .data(data.into()),
    );

    let obj = templ.new_instance(scope).unwrap();
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    let new_int = v8::Integer::new(scope, 9);
    eval(scope, "obj.key = 9");
    let internal_field: v8::Local<v8::Value> = obj
      .get_internal_field(scope, 0)
      .unwrap()
      .try_into()
      .unwrap();
    assert!(internal_field.strict_equals(new_int.into()));
    // Falls back on standard setter
    assert!(eval(scope, "obj.key2 = null; obj.key2").unwrap().is_null());

    // Accessor property
    let getter = v8::FunctionTemplate::new(scope, fortytwo_callback);
    fn property_setter(
      scope: &mut v8::PinScope,
      args: v8::FunctionCallbackArguments,
      _: v8::ReturnValue<v8::Value>,
    ) {
      let this = args.this();

      assert!(args.data().is_undefined());

      let ret = v8::Integer::new(scope, 69);
      assert!(this.set_internal_field(0, ret.into()));
    }

    let setter = v8::FunctionTemplate::new(scope, property_setter);

    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);

    // Getter
    let key = v8::String::new(scope, "key1").unwrap();
    templ.set_accessor_property(
      key.into(),
      Some(getter),
      None,
      v8::PropertyAttribute::default(),
    );

    // Setter
    let key = v8::String::new(scope, "key2").unwrap();
    templ.set_accessor_property(
      key.into(),
      None,
      Some(setter),
      v8::PropertyAttribute::default(),
    );

    let obj = templ.new_instance(scope).unwrap();
    let int = v8::Integer::new(scope, 42);
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    assert!(eval(scope, "obj.key1").unwrap().strict_equals(int.into()));
    assert!(
      eval(scope, "obj.key2 = 123; obj.key2")
        .unwrap()
        .is_undefined()
    );
  }
}

#[test]
fn property_handler_should_throw_on_error() {
  // What each write callback was told about its caller, in call order.
  static SEEN: std::sync::Mutex<Vec<bool>> = std::sync::Mutex::new(Vec::new());
  // How often the getter ran (it asserts what it is told itself).
  static GETTER_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let setter = |_: &mut v8::PinScope,
                _: v8::Local<v8::Name>,
                _: v8::Local<v8::Value>,
                args: v8::PropertyCallbackArguments,
                _: v8::ReturnValue<v8::Boolean>| {
    SEEN.lock().unwrap().push(args.should_throw_on_error());
    v8::Intercepted::kYes
  };
  let definer = |_: &mut v8::PinScope,
                 _: v8::Local<v8::Name>,
                 _: &v8::PropertyDescriptor,
                 args: v8::PropertyCallbackArguments,
                 _: v8::ReturnValue<v8::Boolean>| {
    SEEN.lock().unwrap().push(args.should_throw_on_error());
    v8::Intercepted::kYes
  };
  let deleter = |_: &mut v8::PinScope,
                 _: v8::Local<v8::Name>,
                 args: v8::PropertyCallbackArguments,
                 _: v8::ReturnValue<v8::Boolean>| {
    SEEN.lock().unwrap().push(args.should_throw_on_error());
    v8::Intercepted::kYes
  };
  let getter = |_: &mut v8::PinScope,
                _: v8::Local<v8::Name>,
                args: v8::PropertyCallbackArguments,
                _: v8::ReturnValue<v8::Value>| {
    // Only a write is told the caller's strictness.
    assert!(!args.should_throw_on_error());
    GETTER_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    v8::Intercepted::kNo
  };
  // An accessor setter (`PropertyCallbackInfo<void>`) is told too.
  let accessor_getter =
    |_: &mut v8::PinScope,
     _: v8::Local<v8::Name>,
     _: v8::PropertyCallbackArguments,
     _: v8::ReturnValue<v8::Value>| {};
  let accessor_setter = |_: &mut v8::PinScope,
                         _: v8::Local<v8::Name>,
                         _: v8::Local<v8::Value>,
                         args: v8::PropertyCallbackArguments,
                         _: v8::ReturnValue<()>| {
    SEEN.lock().unwrap().push(args.should_throw_on_error());
  };

  let templ = v8::ObjectTemplate::new(scope);
  templ.set_named_property_handler(
    v8::NamedPropertyHandlerConfiguration::new()
      .getter(getter)
      .setter(setter)
      .definer(definer)
      .deleter(deleter),
  );
  let obj = templ.new_instance(scope).unwrap();
  let name = v8::String::new(scope, "obj").unwrap();
  context.global(scope).set(scope, name.into(), obj.into());

  let accessor_templ = v8::ObjectTemplate::new(scope);
  let key = v8::String::new(scope, "x").unwrap();
  accessor_templ.set_accessor_with_setter(
    key.into(),
    accessor_getter,
    accessor_setter,
  );
  let acc = accessor_templ.new_instance(scope).unwrap();
  let name = v8::String::new(scope, "acc").unwrap();
  context.global(scope).set(scope, name.into(), acc.into());

  for (source, expected) in [
    ("obj.x = 1", false),
    ("'use strict'; obj.x = 1", true),
    ("(function () { 'use strict'; obj.x = 1; })()", true),
    ("Reflect.set(obj, 'x', 1)", false),
    ("'use strict'; Reflect.set(obj, 'x', 1)", false),
    ("Object.assign(obj, { x: 1 })", true),
    ("Object.defineProperty(obj, 'x', { value: 1 })", true),
    ("Reflect.defineProperty(obj, 'x', { value: 1 })", false),
    ("delete obj.x", false),
    ("'use strict'; delete obj.x", true),
    ("acc.x = 1", false),
    ("'use strict'; acc.x = 1", true),
    ("Reflect.set(acc, 'x', 1)", false),
  ] {
    SEEN.lock().unwrap().clear();
    eval(scope, source).unwrap();
    let seen = SEEN.lock().unwrap().clone();
    assert_eq!(seen, vec![expected], "{source}");
  }

  // The getter is asked too, and told `false` (its own assertion).
  GETTER_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
  SEEN.lock().unwrap().clear();
  eval(scope, "obj.x").unwrap();
  assert_eq!(GETTER_CALLS.load(std::sync::atomic::Ordering::SeqCst), 1);
  assert!(SEEN.lock().unwrap().is_empty());
}

#[test]
fn object_template_set_named_property_handler() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    let getter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Value>| {
      let fallthrough_key = v8::String::new(scope, "fallthrough").unwrap();
      if key.strict_equals(fallthrough_key.into()) {
        return v8::Intercepted::kNo;
      }

      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let internal_field = this
        .get_internal_field(scope, 0)
        .unwrap()
        .try_into()
        .unwrap();
      rv.set(internal_field);
      v8::Intercepted::kYes
    };

    let setter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  value: v8::Local<v8::Value>,
                  args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Boolean>| {
      let fallthrough_key = v8::String::new(scope, "fallthrough").unwrap();
      if key.strict_equals(fallthrough_key.into()) {
        return v8::Intercepted::kNo;
      }

      let panic_on_get = v8::String::new(scope, "panicOnGet").unwrap();
      if key.strict_equals(panic_on_get.into()) {
        return v8::Intercepted::kNo;
      }

      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      assert!(value.is_int32());
      assert!(this.set_internal_field(0, value.into()));

      rv.set_bool(true);
      v8::Intercepted::kYes
    };

    let query = |scope: &mut v8::PinScope,
                 key: v8::Local<v8::Name>,
                 args: v8::PropertyCallbackArguments,
                 mut rv: v8::ReturnValue<v8::Integer>| {
      let fallthrough_key = v8::String::new(scope, "fallthrough").unwrap();
      if key.strict_equals(fallthrough_key.into()) {
        return v8::Intercepted::kNo;
      }

      let panic_on_get = v8::String::new(scope, "panicOnGet").unwrap();
      if key.strict_equals(panic_on_get.into()) {
        return v8::Intercepted::kNo;
      }

      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "key").unwrap();
      assert!(key.strict_equals(expected_key.into()));
      // PropertyAttribute::READ_ONLY
      rv.set_int32(1);
      let expected_value = v8::Integer::new(scope, 42);
      let internal_field: v8::Local<v8::Value> = this
        .get_internal_field(scope, 0)
        .unwrap()
        .try_into()
        .unwrap();
      assert!(internal_field.strict_equals(expected_value.into()));
      v8::Intercepted::kYes
    };

    let deleter = |scope: &mut v8::PinScope,
                   key: v8::Local<v8::Name>,
                   args: v8::PropertyCallbackArguments,
                   mut rv: v8::ReturnValue<v8::Boolean>| {
      let fallthrough_key = v8::String::new(scope, "fallthrough").unwrap();
      if key.strict_equals(fallthrough_key.into()) {
        return v8::Intercepted::kNo;
      }

      let this = args.holder();

      let expected_key = v8::String::new(scope, "key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      assert!(this.set_internal_field(0, v8::undefined(scope).into()));

      rv.set_bool(true);
      v8::Intercepted::kYes
    };

    let enumerator = |scope: &mut v8::PinScope,
                      args: v8::PropertyCallbackArguments,
                      mut rv: v8::ReturnValue<v8::Array>| {
      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      // Validate is the current object.
      let expected_value = v8::Integer::new(scope, 42);
      let internal_field: v8::Local<v8::Value> = this
        .get_internal_field(scope, 0)
        .unwrap()
        .try_into()
        .unwrap();
      assert!(internal_field.strict_equals(expected_value.into()));

      let key: v8::Local<v8::Name> =
        v8::String::new(scope, "key").unwrap().into();
      let result = v8::Array::new_with_elements(scope, &[key.into()]);
      rv.set(result);
    };

    let definer = |scope: &mut v8::PinScope,
                   key: v8::Local<v8::Name>,
                   desc: &v8::PropertyDescriptor,
                   args: v8::PropertyCallbackArguments,
                   mut rv: v8::ReturnValue<v8::Boolean>| {
      let fallthrough_key = v8::String::new(scope, "fallthrough").unwrap();
      if key.strict_equals(fallthrough_key.into()) {
        return v8::Intercepted::kNo;
      }

      let this = args.holder();

      let expected_key = v8::String::new(scope, "key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      assert!(desc.has_enumerable());
      assert!(desc.has_configurable());
      assert!(desc.has_writable());
      assert!(desc.has_value());
      assert!(!desc.has_get());
      assert!(!desc.has_set());

      assert!(desc.enumerable());
      assert!(desc.configurable());
      assert!(desc.writable());

      let value = desc.value();

      assert!(value.is_int32());
      assert!(this.set_internal_field(0, value.into()));

      rv.set_bool(true);
      v8::Intercepted::kYes
    };

    let descriptor = |scope: &mut v8::PinScope,
                      key: v8::Local<v8::Name>,
                      args: v8::PropertyCallbackArguments,
                      mut rv: v8::ReturnValue<v8::Value>| {
      let fallthrough_key = v8::String::new(scope, "fallthrough").unwrap();
      if key.strict_equals(fallthrough_key.into()) {
        return v8::Intercepted::kNo;
      }

      let this = args.holder();

      let expected_key = v8::String::new(scope, "key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let descriptor = v8::Object::new(scope);
      let value_key = v8::String::new(scope, "value").unwrap();
      let data = this.get_internal_field(scope, 0).unwrap();
      let value = data.try_into().unwrap();
      descriptor.set(scope, value_key.into(), value);
      let enumerable_key = v8::String::new(scope, "enumerable").unwrap();
      let enumerable = v8::Boolean::new(scope, true);
      descriptor.set(scope, enumerable_key.into(), enumerable.into());
      let configurable_key = v8::String::new(scope, "configurable").unwrap();
      let configurable = v8::Boolean::new(scope, true);
      descriptor.set(scope, configurable_key.into(), configurable.into());
      let writable_key = v8::String::new(scope, "writable").unwrap();
      let writable = v8::Boolean::new(scope, true);
      descriptor.set(scope, writable_key.into(), writable.into());

      rv.set(descriptor.into());
      v8::Intercepted::kYes
    };

    let name = v8::String::new(scope, "obj").unwrap();

    // Lone getter
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    templ.set_named_property_handler(
      v8::NamedPropertyHandlerConfiguration::new().getter(getter),
    );

    let obj = templ.new_instance(scope).unwrap();
    let int = v8::Integer::new(scope, 42);
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    assert!(eval(scope, "obj.key").unwrap().strict_equals(int.into()));
    assert!(eval(scope, "obj.fallthrough").unwrap().is_undefined());
    assert!(
      eval(scope, "obj.fallthrough = 'a'; obj.fallthrough")
        .unwrap()
        .is_string()
    );
    let internal_field: v8::Local<v8::Value> = obj
      .get_internal_field(scope, 0)
      .unwrap()
      .try_into()
      .unwrap();
    assert!(internal_field.strict_equals(int.into()));

    // Getter + setter + deleter
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    templ.set_named_property_handler(
      v8::NamedPropertyHandlerConfiguration::new()
        .getter(getter)
        .setter(setter)
        .deleter(deleter),
    );

    let obj = templ.new_instance(scope).unwrap();
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    let new_int = v8::Integer::new(scope, 9);
    eval(scope, "obj.key = 9");
    let internal_field: v8::Local<v8::Value> = obj
      .get_internal_field(scope, 0)
      .unwrap()
      .try_into()
      .unwrap();
    assert!(internal_field.strict_equals(new_int.into()));
    assert!(eval(scope, "delete obj.key").unwrap().boolean_value(scope));
    let internal_field: v8::Local<v8::Value> = obj
      .get_internal_field(scope, 0)
      .unwrap()
      .try_into()
      .unwrap();
    assert!(internal_field.is_undefined());
    assert!(eval(scope, "delete obj.key").unwrap().boolean_value(scope));

    assert!(
      eval(scope, "obj.fallthrough = 'a'; obj.fallthrough")
        .unwrap()
        .is_string()
    );
    let internal_field: v8::Local<v8::Value> = obj
      .get_internal_field(scope, 0)
      .unwrap()
      .try_into()
      .unwrap();
    assert!(internal_field.is_undefined());
    assert!(
      eval(scope, "delete obj.fallthrough")
        .unwrap()
        .boolean_value(scope)
    );
    assert!(eval(scope, "obj.fallthrough").unwrap().is_undefined());

    // query descriptor
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    templ.set_named_property_handler(
      v8::NamedPropertyHandlerConfiguration::new().query(query),
    );

    let obj = templ.new_instance(scope).unwrap();
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    assert!(eval(scope, "'key' in obj").unwrap().boolean_value(scope));
    assert!(
      !eval(scope, "'fallthrough' in obj")
        .unwrap()
        .boolean_value(scope)
    );
    eval(scope, "obj.fallthrough = 'a'").unwrap();
    assert!(
      eval(scope, "'fallthrough' in obj")
        .unwrap()
        .boolean_value(scope)
    );

    // enumerator
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    templ.set_named_property_handler(
      v8::NamedPropertyHandlerConfiguration::new().enumerator(enumerator),
    );

    let obj = templ.new_instance(scope).unwrap();
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    let arr = eval(scope, "Object.keys(obj)").unwrap().cast::<v8::Array>();
    assert_eq!(arr.length(), 1);
    let index = v8::Integer::new(scope, 0);
    let result = arr.get(scope, index.into()).unwrap();
    let expected = v8::String::new(scope, "key").unwrap();
    assert!(expected.strict_equals(result));
    eval(scope, "obj.fallthrough = 'a'").unwrap();
    let arr = eval(scope, "Object.keys(obj)").unwrap().cast::<v8::Array>();

    assert_eq!(arr.length(), 2);

    // definer
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    templ.set_named_property_handler(
      v8::NamedPropertyHandlerConfiguration::new().definer(definer),
    );

    let obj = templ.new_instance(scope).unwrap();
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    eval(
      scope,
      "Object.defineProperty(obj, 'key', { value: 9, enumerable: true, configurable: true, writable: true })",
    )
    .unwrap();
    let internal_field: v8::Local<v8::Value> = obj
      .get_internal_field(scope, 0)
      .unwrap()
      .try_into()
      .unwrap();
    assert!(internal_field.strict_equals(new_int.into()));
    assert!(eval(
      scope,
      "Object.defineProperty(obj, 'fallthrough', { value: 'a' }); obj.fallthrough"
    )
    .unwrap()
    .is_string());

    // descriptor
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    templ.set_named_property_handler(
      v8::NamedPropertyHandlerConfiguration::new().descriptor(descriptor),
    );

    let obj = templ.new_instance(scope).unwrap();
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    let desc = eval(scope, "Object.getOwnPropertyDescriptor(obj, 'key')")
      .unwrap()
      .to_object(scope)
      .unwrap();
    let expected_value = v8::Integer::new(scope, 42);
    let value_key = v8::String::new(scope, "value").unwrap().into();
    assert!(
      desc
        .get(scope, value_key)
        .unwrap()
        .strict_equals(expected_value.into())
    );
    let enumerable_key = v8::String::new(scope, "enumerable").unwrap().into();
    assert!(
      desc
        .get(scope, enumerable_key)
        .unwrap()
        .boolean_value(scope)
    );
    let configurable_key =
      v8::String::new(scope, "configurable").unwrap().into();
    assert!(
      desc
        .get(scope, configurable_key)
        .unwrap()
        .boolean_value(scope)
    );
    let writable_key = v8::String::new(scope, "writable").unwrap().into();
    assert!(desc.get(scope, writable_key).unwrap().boolean_value(scope));
    assert!(
      eval(scope, "Object.getOwnPropertyDescriptor(obj, 'fallthrough')")
        .unwrap()
        .is_undefined()
    );

    // Getter + Setter + Query + NON_MASKING
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_internal_field_count(1);
    templ.set_named_property_handler(
      v8::NamedPropertyHandlerConfiguration::new()
        .getter(getter)
        .setter(setter)
        .query(query)
        .flags(v8::PropertyHandlerFlags::NON_MASKING),
    );

    let obj = templ.new_instance(scope).unwrap();
    obj.set_internal_field(0, int.into());
    scope.get_current_context().global(scope).set(
      scope,
      name.into(),
      obj.into(),
    );
    assert!(
      !eval(scope, "'panicOnGet' in obj")
        .unwrap()
        .boolean_value(scope)
    );
    eval(scope, "obj.panicOnGet = 'x'").unwrap();
    assert!(
      eval(scope, "'panicOnGet' in obj")
        .unwrap()
        .boolean_value(scope)
    );
    assert!(eval(scope, "obj.panicOnGet").unwrap().is_string());

    // Test `v8::NamedPropertyHandlerConfiguration::*_raw()` methods
    {
      let templ = v8::ObjectTemplate::new(scope);
      templ.set_internal_field_count(1);
      templ.set_named_property_handler(
        v8::NamedPropertyHandlerConfiguration::new()
          .getter_raw(getter.map_fn_to())
          .setter_raw(setter.map_fn_to())
          .query_raw(query.map_fn_to())
          .flags(v8::PropertyHandlerFlags::NON_MASKING),
      );

      let obj = templ.new_instance(scope).unwrap();
      obj.set_internal_field(0, int.into());
      scope.get_current_context().global(scope).set(
        scope,
        name.into(),
        obj.into(),
      );
      assert!(
        !eval(scope, "'panicOnGet' in obj")
          .unwrap()
          .boolean_value(scope)
      );
      eval(scope, "obj.panicOnGet = 'x'").unwrap();
      assert!(
        eval(scope, "'panicOnGet' in obj")
          .unwrap()
          .boolean_value(scope)
      );
      assert!(eval(scope, "obj.panicOnGet").unwrap().is_string());
    }
  }
}

#[test]
fn object_template_set_indexed_property_handler() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let getter = |scope: &mut v8::PinScope,
                index: u32,
                args: v8::PropertyCallbackArguments,
                mut rv: v8::ReturnValue<v8::Value>| {
    let this = args.holder();

    assert_eq!(args.holder(), this);
    assert!(args.data().is_undefined());
    assert!(!args.should_throw_on_error());

    let expected_index = 37;
    assert!(index.eq(&expected_index));
    let internal_field = this
      .get_internal_field(scope, 0)
      .unwrap()
      .try_into()
      .unwrap();
    rv.set(internal_field);
    v8::Intercepted::kYes
  };

  let setter = |_scope: &mut v8::PinScope,
                index: u32,
                value: v8::Local<v8::Value>,
                args: v8::PropertyCallbackArguments,
                mut rv: v8::ReturnValue<v8::Boolean>| {
    let this = args.holder();

    assert!(args.data().is_undefined());
    assert!(!args.should_throw_on_error());

    assert_eq!(index, 37);

    assert!(value.is_int32());
    assert!(this.set_internal_field(0, value.into()));

    rv.set_bool(true);
    v8::Intercepted::kYes
  };

  let query = |_scope: &mut v8::PinScope,
               index: u32,
               _args: v8::PropertyCallbackArguments,
               mut rv: v8::ReturnValue<v8::Integer>| {
    if index == 12 {
      return v8::Intercepted::kNo;
    }

    assert_eq!(index, 37);

    // PropertyAttribute::READ_ONLY
    rv.set_int32(1);
    v8::Intercepted::kYes
  };

  let deleter = |_scope: &mut v8::PinScope,
                 index: u32,
                 _args: v8::PropertyCallbackArguments,
                 mut rv: v8::ReturnValue<v8::Boolean>| {
    assert_eq!(index, 37);

    rv.set_bool(false);
    v8::Intercepted::kYes
  };

  let enumerator = |scope: &mut v8::PinScope,
                    args: v8::PropertyCallbackArguments,
                    mut rv: v8::ReturnValue<v8::Array>| {
    let this = args.holder();

    assert!(args.data().is_undefined());
    assert!(!args.should_throw_on_error());

    // Validate is the current object.
    let expected_value = v8::Integer::new(scope, 42);
    let internal_field: v8::Local<v8::Value> = this
      .get_internal_field(scope, 0)
      .unwrap()
      .try_into()
      .unwrap();
    assert!(internal_field.strict_equals(expected_value.into()));

    let key = v8::Integer::new(scope, 37);
    let result = v8::Array::new_with_elements(scope, &[key.into()]);
    rv.set(result);
  };

  let definer = |_scope: &mut v8::PinScope,
                 index: u32,
                 desc: &v8::PropertyDescriptor,
                 args: v8::PropertyCallbackArguments,
                 mut rv: v8::ReturnValue<v8::Boolean>| {
    let this = args.holder();

    assert_eq!(index, 37);

    assert!(!desc.has_enumerable());
    assert!(!desc.has_configurable());
    assert!(!desc.has_writable());
    assert!(desc.has_value());
    assert!(!desc.has_get());
    assert!(!desc.has_set());

    let value = desc.value();
    this.set_internal_field(0, value.into());

    rv.set_bool(true);
    v8::Intercepted::kYes
  };

  let descriptor = |scope: &mut v8::PinScope,
                    index: u32,
                    args: v8::PropertyCallbackArguments,
                    mut rv: v8::ReturnValue<v8::Value>| {
    let this = args.holder();

    assert_eq!(index, 37);

    let descriptor = v8::Object::new(scope);
    let value_key = v8::String::new(scope, "value").unwrap();
    let data = this.get_internal_field(scope, 0).unwrap();
    let value = data.try_into().unwrap();
    descriptor.set(scope, value_key.into(), value);
    let enumerable_key = v8::String::new(scope, "enumerable").unwrap();
    let enumerable = v8::Boolean::new(scope, true);
    descriptor.set(scope, enumerable_key.into(), enumerable.into());
    let configurable_key = v8::String::new(scope, "configurable").unwrap();
    let configurable = v8::Boolean::new(scope, true);
    descriptor.set(scope, configurable_key.into(), configurable.into());
    let writable_key = v8::String::new(scope, "writable").unwrap();
    let writable = v8::Boolean::new(scope, true);
    descriptor.set(scope, writable_key.into(), writable.into());

    rv.set(descriptor.into());
    v8::Intercepted::kYes
  };

  let name = v8::String::new(scope, "obj").unwrap();

  // Lone getter
  let templ = v8::ObjectTemplate::new(scope);
  templ.set_internal_field_count(1);
  templ.set_indexed_property_handler(
    v8::IndexedPropertyHandlerConfiguration::new().getter(getter),
  );

  let obj = templ.new_instance(scope).unwrap();
  let int = v8::Integer::new(scope, 42);
  obj.set_internal_field(0, int.into());
  scope
    .get_current_context()
    .global(scope)
    .set(scope, name.into(), obj.into());
  assert!(eval(scope, "obj[37]").unwrap().strict_equals(int.into()));

  // Getter + setter + deleter
  let templ = v8::ObjectTemplate::new(scope);
  templ.set_internal_field_count(1);
  templ.set_indexed_property_handler(
    v8::IndexedPropertyHandlerConfiguration::new()
      .getter(getter)
      .setter(setter)
      .deleter(deleter),
  );

  let obj = templ.new_instance(scope).unwrap();
  obj.set_internal_field(0, int.into());
  scope
    .get_current_context()
    .global(scope)
    .set(scope, name.into(), obj.into());
  let new_int = v8::Integer::new(scope, 9);
  eval(scope, "obj[37] = 9");
  let internal_field: v8::Local<v8::Value> = obj
    .get_internal_field(scope, 0)
    .unwrap()
    .try_into()
    .unwrap();
  assert!(internal_field.strict_equals(new_int.into()));

  assert!(!eval(scope, "delete obj[37]").unwrap().boolean_value(scope));

  // Query
  let templ = v8::ObjectTemplate::new(scope);
  templ.set_internal_field_count(1);
  templ.set_indexed_property_handler(
    v8::IndexedPropertyHandlerConfiguration::new().query(query),
  );

  let obj = templ.new_instance(scope).unwrap();
  obj.set_internal_field(0, int.into());
  scope
    .get_current_context()
    .global(scope)
    .set(scope, name.into(), obj.into());
  assert!(eval(scope, "'37' in obj").unwrap().boolean_value(scope));

  // Enumerator
  let templ = v8::ObjectTemplate::new(scope);
  templ.set_internal_field_count(1);
  templ.set_indexed_property_handler(
    v8::IndexedPropertyHandlerConfiguration::new()
      .getter(getter)
      .enumerator(enumerator),
  );

  let obj = templ.new_instance(scope).unwrap();
  obj.set_internal_field(0, int.into());
  scope
    .get_current_context()
    .global(scope)
    .set(scope, name.into(), obj.into());

  let value = eval(
    scope,
    "
    let value = -1;
    for (const i in obj) {
      value = obj[i];
   }
   value
   ",
  )
  .unwrap();
  assert!(value.strict_equals(int.into()));

  // Definer
  let templ = v8::ObjectTemplate::new(scope);
  templ.set_internal_field_count(1);
  templ.set_indexed_property_handler(
    v8::IndexedPropertyHandlerConfiguration::new().definer(definer),
  );

  let obj = templ.new_instance(scope).unwrap();
  obj.set_internal_field(0, int.into());
  scope
    .get_current_context()
    .global(scope)
    .set(scope, name.into(), obj.into());
  eval(scope, "Object.defineProperty(obj, 37, { value: 9 })").unwrap();
  let internal_field: v8::Local<v8::Value> = obj
    .get_internal_field(scope, 0)
    .unwrap()
    .try_into()
    .unwrap();
  assert!(internal_field.strict_equals(new_int.into()));

  // Descriptor
  let templ = v8::ObjectTemplate::new(scope);
  templ.set_internal_field_count(1);
  templ.set_indexed_property_handler(
    v8::IndexedPropertyHandlerConfiguration::new().descriptor(descriptor),
  );

  let obj = templ.new_instance(scope).unwrap();
  obj.set_internal_field(0, int.into());
  scope
    .get_current_context()
    .global(scope)
    .set(scope, name.into(), obj.into());
  let desc = eval(scope, "Object.getOwnPropertyDescriptor(obj, 37)")
    .unwrap()
    .to_object(scope)
    .unwrap();
  let value_key = v8::String::new(scope, "value").unwrap().into();
  assert!(
    desc
      .get(scope, value_key)
      .unwrap()
      .strict_equals(int.into())
  );
  let enumerable_key = v8::String::new(scope, "enumerable").unwrap().into();
  assert!(
    desc
      .get(scope, enumerable_key)
      .unwrap()
      .boolean_value(scope)
  );
  let configurable_key = v8::String::new(scope, "configurable").unwrap().into();
  assert!(
    desc
      .get(scope, configurable_key)
      .unwrap()
      .boolean_value(scope)
  );
  let writable_key = v8::String::new(scope, "writable").unwrap().into();
  assert!(desc.get(scope, writable_key).unwrap().boolean_value(scope));
}

#[test]
fn indexed_property_handler_non_masking() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let getter = |scope: &mut v8::PinScope,
                index: u32,
                _args: v8::PropertyCallbackArguments,
                mut rv: v8::ReturnValue<v8::Value>| {
    let value = v8::Integer::new(scope, (index as i32) * 100);
    rv.set(value.into());
    v8::Intercepted::kYes
  };

  let templ = v8::ObjectTemplate::new(scope);
  templ.set_indexed_property_handler(
    v8::IndexedPropertyHandlerConfiguration::new()
      .getter(getter)
      .flags(v8::PropertyHandlerFlags::NON_MASKING),
  );

  let obj = templ.new_instance(scope).unwrap();
  let name = v8::String::new(scope, "obj").unwrap();
  scope
    .get_current_context()
    .global(scope)
    .set(scope, name.into(), obj.into());

  // Without a real element, the interceptor handles the access.
  let val = eval(scope, "obj[5]").unwrap();
  assert!(val.is_int32());
  assert_eq!(val.int32_value(scope).unwrap(), 500);

  // Store a real indexed element on the instance.
  let real_value = v8::Integer::new(scope, 7);
  obj.set_index(scope, 5, real_value.into());

  // With NON_MASKING, the real element takes priority over the interceptor.
  let val = eval(scope, "obj[5]").unwrap();
  assert_eq!(val.int32_value(scope).unwrap(), 7);

  // Other indices still fall through to the interceptor.
  let val = eval(scope, "obj[3]").unwrap();
  assert_eq!(val.int32_value(scope).unwrap(), 300);
}

#[test]
fn object() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let null: v8::Local<v8::Value> = v8::null(scope).into();
    let n1: v8::Local<v8::Name> = v8::String::new(scope, "a").unwrap().into();
    let n2: v8::Local<v8::Name> = v8::String::new(scope, "b").unwrap().into();
    let p = v8::String::new(scope, "p").unwrap().into();
    let v1: v8::Local<v8::Value> = v8::Number::new(scope, 1.0).into();
    let v2: v8::Local<v8::Value> = v8::Number::new(scope, 2.0).into();
    let object = v8::Object::with_prototype_and_properties(
      scope,
      null,
      &[n1, n2],
      &[v1, v2],
    );
    assert!(!object.is_null_or_undefined());
    let lhs = object.get_creation_context(scope).unwrap().global(scope);
    let rhs = context.global(scope);
    assert!(lhs.strict_equals(rhs.into()));

    let object_ = v8::Object::new(scope);
    assert!(!object_.is_null_or_undefined());
    let id = object_.get_identity_hash();
    assert_eq!(id.get() as u32, object_.get_hash());
    assert_ne!(id.get() as u32, v8::Object::new(scope).get_hash());

    assert!(object.has(scope, n1.into()).unwrap());
    assert!(object.has_own_property(scope, n1).unwrap());
    let n_unused = v8::String::new(scope, "unused").unwrap();
    assert!(!object.has(scope, n_unused.into()).unwrap());
    assert!(!object.has_own_property(scope, n_unused.into()).unwrap());
    assert!(object.delete(scope, n1.into()).unwrap());
    assert!(!object.has(scope, n1.into()).unwrap());
    assert!(!object.has_own_property(scope, n1).unwrap());

    let global = context.global(scope);
    let object_string = v8::String::new(scope, "o").unwrap().into();
    global.set(scope, object_string, object.into());

    assert!(eval(scope, "Object.isExtensible(o)").unwrap().is_true());
    assert!(eval(scope, "Object.isSealed(o)").unwrap().is_false());
    assert!(eval(scope, "Object.isFrozen(o)").unwrap().is_false());

    assert!(
      object
        .set_integrity_level(scope, v8::IntegrityLevel::Sealed)
        .unwrap()
    );

    assert!(eval(scope, "Object.isExtensible(o)").unwrap().is_false());
    assert!(eval(scope, "Object.isSealed(o)").unwrap().is_true());
    assert!(eval(scope, "Object.isFrozen(o)").unwrap().is_false());
    // Creating new properties is not allowed anymore
    eval(scope, "o.p = true").unwrap();
    assert!(!object.has(scope, p).unwrap());
    // Deleting properties is not allowed anymore
    eval(scope, "delete o.b").unwrap();
    assert!(object.has(scope, n2.into()).unwrap());
    // But we can still write new values.
    assert!(eval(scope, "o.b = true; o.b").unwrap().is_true());

    assert!(
      object
        .set_integrity_level(scope, v8::IntegrityLevel::Frozen)
        .unwrap()
    );

    assert!(eval(scope, "Object.isExtensible(o)").unwrap().is_false());
    assert!(eval(scope, "Object.isSealed(o)").unwrap().is_true());
    assert!(eval(scope, "Object.isFrozen(o)").unwrap().is_true());
    // Creating new properties is not allowed anymore
    eval(scope, "o.p = true").unwrap();
    assert!(!object.has(scope, p).unwrap());
    // Deleting properties is not allowed anymore
    eval(scope, "delete o.b").unwrap();
    assert!(object.has(scope, n2.into()).unwrap());
    // And we can also not write new values
    assert!(eval(scope, "o.b = false; o.b").unwrap().is_true());
  }
}

#[test]
fn map() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let map = v8::Map::new(scope);
    assert_eq!(map.size(), 0);

    let undefined = v8::undefined(scope).into();

    {
      let key = v8::Object::new(scope).into();
      let value = v8::Integer::new(scope, 1337).into();
      assert_eq!(map.has(scope, key), Some(false));
      assert_eq!(map.get(scope, key), Some(undefined));
      assert_eq!(map.set(scope, key, value), Some(map));

      assert_eq!(map.has(scope, key), Some(true));
      assert_eq!(map.size(), 1);
      assert_eq!(map.get(scope, key), Some(value));
    }

    map.clear();
    assert_eq!(map.size(), 0);

    {
      let key = v8::String::new(scope, "key").unwrap().into();
      let value = v8::Integer::new(scope, 42).into();

      assert_eq!(map.delete(scope, key), Some(false));

      map.set(scope, key, value);
      assert_eq!(map.size(), 1);

      assert_eq!(map.delete(scope, key), Some(true));
      assert_eq!(map.size(), 0);
    }
  }
}

#[test]
fn set() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let set = v8::Set::new(scope);
    assert_eq!(set.size(), 0);

    {
      let key = v8::Object::new(scope).into();
      assert_eq!(set.has(scope, key), Some(false));
      assert_eq!(set.add(scope, key), Some(set));

      assert_eq!(set.has(scope, key), Some(true));
      assert_eq!(set.size(), 1);
    }

    set.clear();
    assert_eq!(set.size(), 0);

    {
      let key = v8::String::new(scope, "key").unwrap().into();

      assert_eq!(set.delete(scope, key), Some(false));

      set.add(scope, key);
      assert_eq!(set.size(), 1);

      assert_eq!(set.delete(scope, key), Some(true));
      assert_eq!(set.size(), 0);
    }
  }
}

#[test]
fn array() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let s1 = v8::String::new(scope, "a").unwrap();
    let s2 = v8::String::new(scope, "b").unwrap();
    let array = v8::Array::new(scope, 2);
    assert_eq!(array.length(), 2);
    let lhs = array.get_creation_context(scope).unwrap().global(scope);
    let rhs = context.global(scope);
    assert!(lhs.strict_equals(rhs.into()));
    array.set_index(scope, 0, s1.into());
    array.set_index(scope, 1, s2.into());

    let maybe_v1 = array.get_index(scope, 0);
    assert!(maybe_v1.is_some());
    assert!(maybe_v1.unwrap().same_value(s1.into()));
    let maybe_v2 = array.get_index(scope, 1);
    assert!(maybe_v2.is_some());
    assert!(maybe_v2.unwrap().same_value(s2.into()));

    let array = v8::Array::new_with_elements(scope, &[]);
    assert_eq!(array.length(), 0);

    let array = v8::Array::new_with_elements(scope, &[s1.into(), s2.into()]);
    assert_eq!(array.length(), 2);

    let maybe_v1 = array.get_index(scope, 0);
    assert!(maybe_v1.is_some());
    assert!(maybe_v1.unwrap().same_value(s1.into()));
    let maybe_v2 = array.get_index(scope, 1);
    assert!(maybe_v2.is_some());
    assert!(maybe_v2.unwrap().same_value(s2.into()));

    assert!(array.has_index(scope, 1).unwrap());
    assert!(array.delete_index(scope, 1).unwrap());
    assert!(!array.has_index(scope, 1).unwrap());
  }
}

#[test]
fn create_data_property() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    eval(scope, "var a = {};");

    let key = v8::String::new(scope, "a").unwrap();
    let obj = context.global(scope).get(scope, key.into()).unwrap();
    assert!(obj.is_object());
    let obj = obj.to_object(scope).unwrap();
    let key = v8::String::new(scope, "foo").unwrap();
    let value = v8::String::new(scope, "bar").unwrap();
    assert!(
      obj
        .create_data_property(scope, key.into(), value.into())
        .unwrap()
    );
    let actual = obj.get(scope, key.into()).unwrap();
    assert!(value.strict_equals(actual));

    let key2 = v8::String::new(scope, "foo2").unwrap();
    assert!(obj.set(scope, key2.into(), value.into()).unwrap());
    let actual = obj.get(scope, key2.into()).unwrap();
    assert!(value.strict_equals(actual));
  }
}

#[test]
fn object_set_accessor() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

    let getter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Value>| {
      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "getter_key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let int_key = v8::String::new(scope, "int_key").unwrap();
      let int_value = this.get(scope, int_key.into()).unwrap();
      let int_value = v8::Local::<v8::Integer>::try_from(int_value).unwrap();
      assert_eq!(int_value.value(), 42);

      let s = v8::String::new(scope, "hello").unwrap();
      assert!(rv.get(scope).is_undefined());
      rv.set(s.into());

      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    };

    let obj = v8::Object::new(scope);

    let getter_key = v8::String::new(scope, "getter_key").unwrap();
    obj.set_accessor(scope, getter_key.into(), getter);

    let int_key = v8::String::new(scope, "int_key").unwrap();
    let int_value = v8::Integer::new(scope, 42);
    obj.set(scope, int_key.into(), int_value.into());

    let obj_name = v8::String::new(scope, "obj").unwrap();
    context
      .global(scope)
      .set(scope, obj_name.into(), obj.into());

    let actual = eval(scope, "obj.getter_key").unwrap();
    let expected = v8::String::new(scope, "hello").unwrap();
    assert!(actual.strict_equals(expected.into()));

    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
  }
}

#[test]
fn object_set_accessor_with_setter() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

    let getter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Value>| {
      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "getter_setter_key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let int_key = v8::String::new(scope, "int_key").unwrap();
      let int_value = this.get(scope, int_key.into()).unwrap();
      let int_value = v8::Local::<v8::Integer>::try_from(int_value).unwrap();
      assert_eq!(int_value.value(), 42);

      let s = v8::String::new(scope, "hello").unwrap();
      assert!(rv.get(scope).is_undefined());
      rv.set(s.into());

      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    };

    let setter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  value: v8::Local<v8::Value>,
                  args: v8::PropertyCallbackArguments,
                  _rv: v8::ReturnValue<()>| {
      println!("setter called");

      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "getter_setter_key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let int_key = v8::String::new(scope, "int_key").unwrap();
      let int_value = this.get(scope, int_key.into()).unwrap();
      let int_value = v8::Local::<v8::Integer>::try_from(int_value).unwrap();
      assert_eq!(int_value.value(), 42);

      let new_value = v8::Local::<v8::Integer>::try_from(value).unwrap();
      this.set(scope, int_key.into(), new_value.into());

      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    };

    let obj = v8::Object::new(scope);

    let getter_setter_key =
      v8::String::new(scope, "getter_setter_key").unwrap();
    obj.set_accessor_with_setter(
      scope,
      getter_setter_key.into(),
      getter,
      setter,
    );

    let int_key = v8::String::new(scope, "int_key").unwrap();
    let int_value = v8::Integer::new(scope, 42);
    obj.set(scope, int_key.into(), int_value.into());

    let obj_name = v8::String::new(scope, "obj").unwrap();
    context
      .global(scope)
      .set(scope, obj_name.into(), obj.into());

    let actual = eval(scope, "obj.getter_setter_key").unwrap();
    let expected = v8::String::new(scope, "hello").unwrap();
    assert!(actual.strict_equals(expected.into()));

    eval(scope, "obj.getter_setter_key = 123").unwrap();
    assert_eq!(
      obj
        .get(scope, int_key.into())
        .unwrap()
        .to_integer(scope)
        .unwrap()
        .value(),
      123
    );

    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 2);
  }
}

#[test]
fn object_set_accessor_with_setter_with_property() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

    let getter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Value>| {
      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "getter_setter_key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let int_key = v8::String::new(scope, "int_key").unwrap();
      let int_value = this.get(scope, int_key.into()).unwrap();
      let int_value = v8::Local::<v8::Integer>::try_from(int_value).unwrap();
      assert_eq!(int_value.value(), 42);

      let s = v8::String::new(scope, "hello").unwrap();
      assert!(rv.get(scope).is_undefined());
      rv.set(s.into());

      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    };

    let setter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  value: v8::Local<v8::Value>,
                  args: v8::PropertyCallbackArguments,
                  _rv: v8::ReturnValue<()>| {
      println!("setter called");

      let this = args.holder();

      assert!(args.data().is_undefined());
      assert!(!args.should_throw_on_error());

      let expected_key = v8::String::new(scope, "getter_setter_key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let int_key = v8::String::new(scope, "int_key").unwrap();
      let int_value = this.get(scope, int_key.into()).unwrap();
      let int_value = v8::Local::<v8::Integer>::try_from(int_value).unwrap();
      assert_eq!(int_value.value(), 42);

      let new_value = v8::Local::<v8::Integer>::try_from(value).unwrap();
      this.set(scope, int_key.into(), new_value.into());

      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    };

    let obj = v8::Object::new(scope);

    let getter_setter_key =
      v8::String::new(scope, "getter_setter_key").unwrap();
    obj.set_accessor_with_configuration(
      scope,
      getter_setter_key.into(),
      AccessorConfiguration::new(getter)
        .setter(setter)
        .property_attribute(v8::PropertyAttribute::READ_ONLY),
    );

    let int_key = v8::String::new(scope, "int_key").unwrap();
    let int_value = v8::Integer::new(scope, 42);
    obj.set(scope, int_key.into(), int_value.into());

    let obj_name = v8::String::new(scope, "obj").unwrap();
    context
      .global(scope)
      .set(scope, obj_name.into(), obj.into());

    let actual = eval(scope, "obj.getter_setter_key").unwrap();
    let expected = v8::String::new(scope, "hello").unwrap();
    assert!(actual.strict_equals(expected.into()));

    eval(scope, "obj.getter_setter_key = 123").unwrap();
    assert_eq!(
      obj
        .get(scope, int_key.into())
        .unwrap()
        .to_integer(scope)
        .unwrap()
        .value(),
      42 //Since it is read only
    );

    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
  }
}

#[test]
fn object_set_accessor_with_data() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

    let getter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Value>| {
      let this = args.holder();

      assert!(args.data().is_string());
      assert!(!args.should_throw_on_error());

      let data = v8::String::new(scope, "data").unwrap();
      assert!(data.strict_equals(args.data()));

      let expected_key = v8::String::new(scope, "getter_setter_key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let int_key = v8::String::new(scope, "int_key").unwrap();
      let int_value = this.get(scope, int_key.into()).unwrap();
      let int_value = v8::Local::<v8::Integer>::try_from(int_value).unwrap();
      assert_eq!(int_value.value(), 42);

      let s = v8::String::new(scope, "hello").unwrap();
      assert!(rv.get(scope).is_undefined());
      rv.set(s.into());

      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    };

    let setter = |scope: &mut v8::PinScope,
                  key: v8::Local<v8::Name>,
                  value: v8::Local<v8::Value>,
                  args: v8::PropertyCallbackArguments,
                  _rv: v8::ReturnValue<()>| {
      println!("setter called");

      let this = args.holder();

      assert!(args.data().is_string());
      assert!(!args.should_throw_on_error());

      let data = v8::String::new(scope, "data").unwrap();
      assert!(data.strict_equals(args.data()));

      let expected_key = v8::String::new(scope, "getter_setter_key").unwrap();
      assert!(key.strict_equals(expected_key.into()));

      let int_key = v8::String::new(scope, "int_key").unwrap();
      let int_value = this.get(scope, int_key.into()).unwrap();
      let int_value = v8::Local::<v8::Integer>::try_from(int_value).unwrap();
      assert_eq!(int_value.value(), 42);

      let new_value = v8::Local::<v8::Integer>::try_from(value).unwrap();
      this.set(scope, int_key.into(), new_value.into());

      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    };

    let obj = v8::Object::new(scope);

    let getter_setter_key =
      v8::String::new(scope, "getter_setter_key").unwrap();

    let data = v8::String::new(scope, "data").unwrap();
    obj.set_accessor_with_configuration(
      scope,
      getter_setter_key.into(),
      AccessorConfiguration::new(getter)
        .setter(setter)
        .data(data.into()),
    );

    let int_key = v8::String::new(scope, "int_key").unwrap();
    let int_value = v8::Integer::new(scope, 42);
    obj.set(scope, int_key.into(), int_value.into());

    let obj_name = v8::String::new(scope, "obj").unwrap();
    context
      .global(scope)
      .set(scope, obj_name.into(), obj.into());

    let actual = eval(scope, "obj.getter_setter_key").unwrap();
    let expected = v8::String::new(scope, "hello").unwrap();
    assert!(actual.strict_equals(expected.into()));

    eval(scope, "obj.getter_setter_key = 123").unwrap();
    assert_eq!(
      obj
        .get(scope, int_key.into())
        .unwrap()
        .to_integer(scope)
        .unwrap()
        .value(),
      123
    );

    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 2);
  }
}

#[test]
fn object_set_lazy_data_property() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

    let getter = |scope: &mut v8::PinScope,
                  _key: v8::Local<v8::Name>,
                  _args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Value>| {
      let val = v8::String::new(scope, "lazy_value").unwrap();
      rv.set(val.into());
      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    };

    let obj = v8::Object::new(scope);
    let key = v8::String::new(scope, "lazy_key").unwrap();
    assert_eq!(
      obj.set_lazy_data_property(scope, key.into(), getter),
      Some(true)
    );

    let obj_name = v8::String::new(scope, "obj").unwrap();
    context
      .global(scope)
      .set(scope, obj_name.into(), obj.into());

    // First access triggers the getter.
    let actual = eval(scope, "obj.lazy_key").unwrap();
    let expected = v8::String::new(scope, "lazy_value").unwrap();
    assert!(actual.strict_equals(expected.into()));
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);

    // Second access should NOT invoke the getter again —
    // the property has been replaced with a plain data property.
    let actual2 = eval(scope, "obj.lazy_key").unwrap();
    assert!(actual2.strict_equals(expected.into()));
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
  }
}

#[test]
fn promise_resolved() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let maybe_resolver = v8::PromiseResolver::new(scope);
    assert!(maybe_resolver.is_some());
    let resolver = maybe_resolver.unwrap();
    let promise = resolver.get_promise(scope);
    assert!(!promise.has_handler());
    assert_eq!(promise.state(), v8::PromiseState::Pending);
    let value = v8::String::new(scope, "test").unwrap();
    resolver.resolve(scope, value.into());
    assert_eq!(promise.state(), v8::PromiseState::Fulfilled);
    let result = promise.result(scope);
    assert_eq!(result.to_rust_string_lossy(scope), "test".to_string());
    // Resolve again with different value, since promise is already in
    // `Fulfilled` state it should be ignored.
    let value = v8::String::new(scope, "test2").unwrap();
    resolver.resolve(scope, value.into());
    let result = promise.result(scope);
    assert_eq!(result.to_rust_string_lossy(scope), "test".to_string());
  }
}

#[test]
fn promise_rejected() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let maybe_resolver = v8::PromiseResolver::new(scope);
    assert!(maybe_resolver.is_some());
    let resolver = maybe_resolver.unwrap();
    let promise = resolver.get_promise(scope);
    assert!(!promise.has_handler());
    assert_eq!(promise.state(), v8::PromiseState::Pending);
    let value = v8::String::new(scope, "test").unwrap();
    let rejected = resolver.reject(scope, value.into());
    assert!(rejected.unwrap());
    assert_eq!(promise.state(), v8::PromiseState::Rejected);
    let result = promise.result(scope);
    assert_eq!(result.to_rust_string_lossy(scope), "test".to_string());
    // Reject again with different value, since promise is already in `Rejected`
    // state it should be ignored.
    let value = v8::String::new(scope, "test2").unwrap();
    resolver.reject(scope, value.into());
    let result = promise.result(scope);
    assert_eq!(result.to_rust_string_lossy(scope), "test".to_string());
  }
}
#[test]
fn proxy() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let target = v8::Object::new(scope);
    let handler = v8::Object::new(scope);
    let maybe_proxy = v8::Proxy::new(scope, target, handler);
    assert!(maybe_proxy.is_some());
    let proxy = maybe_proxy.unwrap();
    assert!(target == proxy.get_target(scope));
    assert!(handler == proxy.get_handler(scope));
    assert!(!proxy.is_revoked());
    proxy.revoke();
    assert!(proxy.is_revoked());
  }
}

fn fn_callback_external(
  scope: &mut v8::PinScope,
  args: v8::FunctionCallbackArguments,
  mut rv: v8::ReturnValue<v8::Value>,
) {
  assert_eq!(args.length(), 0);
  let data = args.data();
  let external = v8::Local::<v8::External>::try_from(data).unwrap();
  let data =
    unsafe { std::slice::from_raw_parts(external.value() as *mut u8, 5) };
  assert_eq!(&[0, 1, 2, 3, 4], data);
  let s = v8::String::new(scope, "Hello callback!").unwrap();
  assert!(rv.get(scope).is_undefined());
  rv.set(s.into());
}

fn fn_callback(
  scope: &mut v8::PinScope,
  args: v8::FunctionCallbackArguments,
  mut rv: v8::ReturnValue<v8::Value>,
) {
  assert_eq!(args.length(), 0);
  let s = v8::String::new(scope, "Hello callback!").unwrap();
  assert!(rv.get(scope).is_undefined());
  rv.set(s.into());
}

fn fn_callback_new(
  scope: &mut v8::PinScope,
  args: v8::FunctionCallbackArguments,
  mut rv: v8::ReturnValue<v8::Value>,
) {
  assert_eq!(args.length(), 0);
  assert!(args.new_target().is_object());
  assert!(args.is_construct_call());
  let recv = args.this();
  let key = v8::String::new(scope, "works").unwrap();
  let value = v8::Boolean::new(scope, true);
  assert!(recv.set(scope, key.into(), value.into()).unwrap());
  assert!(rv.get(scope).is_undefined());
  rv.set(recv.into());
}

fn fn_callback2(
  scope: &mut v8::PinScope,
  args: v8::FunctionCallbackArguments,
  mut rv: v8::ReturnValue<v8::Value>,
) {
  assert_eq!(args.length(), 2);
  let arg1_val = v8::String::new(scope, "arg1").unwrap();
  let arg1 = args.get(0);
  assert!(arg1.is_string());
  assert!(arg1.strict_equals(arg1_val.into()));

  let arg2_val = v8::Integer::new(scope, 2);
  let arg2 = args.get(1);
  assert!(arg2.is_number());
  assert!(arg2.strict_equals(arg2_val.into()));

  let s = v8::String::new(scope, "Hello callback!").unwrap();
  assert!(rv.get(scope).is_undefined());
  rv.set(s.into());
}

fn fortytwo_callback(
  _: &mut v8::PinScope,
  _: v8::FunctionCallbackArguments,
  mut rv: v8::ReturnValue<v8::Value>,
) {
  rv.set_int32(42);
}

fn data_is_true_callback(
  _scope: &mut v8::PinScope,
  args: v8::FunctionCallbackArguments,
  _rv: v8::ReturnValue<v8::Value>,
) {
  let data = args.data();
  assert!(data.is_true());
}

fn nested_builder<'a>(
  scope: &mut v8::PinScope<'a, '_>,
  args: v8::FunctionCallbackArguments<'a>,
  _: v8::ReturnValue<v8::Value>,
) {
  let arg0 = args.get(0);
  v8::Function::builder(
    |_: &mut v8::PinScope,
     _: v8::FunctionCallbackArguments,
     _: v8::ReturnValue<v8::Value>| {},
  )
  .data(arg0)
  .build(scope);
}

#[test]
fn function_builder_raw() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let global = context.global(scope);
    let recv: v8::Local<v8::Value> = global.into();

    extern "C" fn callback(info: *const v8::FunctionCallbackInfo) {
      let info = unsafe { &*info };
      v8::callback_scope!(unsafe scope, info);
      let args =
        v8::FunctionCallbackArguments::from_function_callback_info(info);
      assert!(args.length() == 1);
      assert!(args.get(0).is_string());

      let mut rv = v8::ReturnValue::from_function_callback_info(info);
      rv.set(
        v8::String::new(scope, "Hello from function!")
          .unwrap()
          .into(),
      );
    }
    let func = v8::Function::new_raw(scope, callback).unwrap();

    let arg0 = v8::String::new(scope, "Hello").unwrap();
    let value = func.call(scope, recv, &[arg0.into()]).unwrap();
    assert!(value.is_string());
    assert_eq!(value.to_rust_string_lossy(scope), "Hello from function!");
  }
}

#[test]
fn function_callback_info_parts() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let global = context.global(scope);
    let recv: v8::Local<v8::Value> = global.into();

    extern "C" fn callback(info: *const v8::FunctionCallbackInfo) {
      let info = unsafe { &*info };
      let parts = info.get_parts();
      v8::callback_scope!(unsafe scope, &parts);
      let args =
        v8::FunctionCallbackArguments::from_function_callback_info_parts(
          info, &parts,
        );
      assert_eq!(args.length(), 1);
      assert!(args.data().is_true());
      assert!(args.get(0).is_string());

      let mut rv = parts.return_value;
      rv.set(
        v8::String::new(scope, "Hello from function parts!")
          .unwrap()
          .into(),
      );
    }

    let data = v8::Boolean::new(scope, true).into();
    let func = v8::Function::builder_raw(callback)
      .data(data)
      .build(scope)
      .unwrap();

    let arg0 = v8::String::new(scope, "Hello").unwrap();
    let value = func.call(scope, recv, &[arg0.into()]).unwrap();
    assert!(value.is_string());
    assert_eq!(
      value.to_rust_string_lossy(scope),
      "Hello from function parts!"
    );
  }
}

#[test]
fn return_value() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let global = context.global(scope);
    let recv: v8::Local<v8::Value> = global.into();

    // set_bool
    {
      let template = v8::FunctionTemplate::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut rv: v8::ReturnValue<v8::Value>| {
          assert_eq!(args.length(), 0);
          assert!(rv.get(scope).is_undefined());
          rv.set_bool(false);
        },
      );

      let function = template
        .get_function(scope)
        .expect("Unable to create function");
      let value = function
        .call(scope, recv, &[])
        .expect("Function call failed");
      assert!(value.is_boolean());
      assert!(!value.is_true());
    }

    // set_int32
    {
      let template = v8::FunctionTemplate::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut rv: v8::ReturnValue<v8::Value>| {
          assert_eq!(args.length(), 0);
          assert!(rv.get(scope).is_undefined());
          rv.set_int32(69);
        },
      );

      let function = template
        .get_function(scope)
        .expect("Unable to create function");
      let value = function
        .call(scope, recv, &[])
        .expect("Function call failed");
      assert!(value.is_int32());
      assert_eq!(value.int32_value(scope).unwrap(), 69);
    }

    // set_uint32
    {
      let template = v8::FunctionTemplate::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut rv: v8::ReturnValue<v8::Value>| {
          assert_eq!(args.length(), 0);
          assert!(rv.get(scope).is_undefined());
          rv.set_uint32(69);
        },
      );

      let function = template
        .get_function(scope)
        .expect("Unable to create function");
      let value = function
        .call(scope, recv, &[])
        .expect("Function call failed");
      assert!(value.is_uint32());
      assert_eq!(value.uint32_value(scope).unwrap(), 69);
    }

    // set_null
    {
      let template = v8::FunctionTemplate::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut rv: v8::ReturnValue<v8::Value>| {
          assert_eq!(args.length(), 0);
          assert!(rv.get(scope).is_undefined());
          rv.set_null();
        },
      );

      let function = template
        .get_function(scope)
        .expect("Unable to create function");
      let value = function
        .call(scope, recv, &[])
        .expect("Function call failed");
      assert!(value.is_null());
    }

    // set_undefined
    {
      let template = v8::FunctionTemplate::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut rv: v8::ReturnValue<v8::Value>| {
          assert_eq!(args.length(), 0);
          assert!(rv.get(scope).is_undefined());
          rv.set_undefined();
        },
      );

      let function = template
        .get_function(scope)
        .expect("Unable to create function");
      let value = function
        .call(scope, recv, &[])
        .expect("Function call failed");
      assert!(value.is_undefined());
    }

    // set_double
    {
      let template = v8::FunctionTemplate::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut rv: v8::ReturnValue<v8::Value>| {
          assert_eq!(args.length(), 0);
          assert!(rv.get(scope).is_undefined());
          rv.set_double(69.420);
        },
      );

      let function = template
        .get_function(scope)
        .expect("Unable to create function");
      let value = function
        .call(scope, recv, &[])
        .expect("Function call failed");
      assert!(value.is_number());
      assert_eq!(value.number_value(scope).unwrap(), 69.420);
    }

    // set_empty_string
    {
      let template = v8::FunctionTemplate::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut rv: v8::ReturnValue<v8::Value>| {
          assert_eq!(args.length(), 0);
          assert!(rv.get(scope).is_undefined());
          rv.set_empty_string();
        },
      );

      let function = template
        .get_function(scope)
        .expect("Unable to create function");
      let value = function
        .call(scope, recv, &[])
        .expect("Function call failed");
      assert!(value.is_string());
      assert_eq!(value.to_rust_string_lossy(scope), "");
    }
  }
}

#[test]
fn function() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let global = context.global(scope);
    let recv: v8::Local<v8::Value> = global.into();

    // Just check that this compiles.
    v8::Function::builder(nested_builder);

    // create function using template
    let fn_template = v8::FunctionTemplate::new(scope, fn_callback);
    let function = fn_template
      .get_function(scope)
      .expect("Unable to create function");
    let lhs = function.get_creation_context(scope).unwrap().global(scope);
    let rhs = context.global(scope);
    assert!(lhs.strict_equals(rhs.into()));
    let value = function
      .call(scope, recv, &[])
      .expect("Function call failed");
    let value_str = value.to_string(scope).unwrap();
    let rust_str = value_str.to_rust_string_lossy(scope);
    assert_eq!(rust_str, "Hello callback!".to_string());

    // create function using template from a raw ptr
    let fn_template =
      v8::FunctionTemplate::new_raw(scope, fn_callback.map_fn_to());
    let function = fn_template
      .get_function(scope)
      .expect("Unable to create function");
    let lhs = function.get_creation_context(scope).unwrap().global(scope);
    let rhs = context.global(scope);
    assert!(lhs.strict_equals(rhs.into()));
    let value = function
      .call(scope, recv, &[])
      .expect("Function call failed");
    let value_str = value.to_string(scope).unwrap();
    let rust_str = value_str.to_rust_string_lossy(scope);
    assert_eq!(rust_str, "Hello callback!".to_string());

    // create function without a template
    let function = v8::Function::new(scope, fn_callback2)
      .expect("Unable to create function");
    let arg1 = v8::String::new(scope, "arg1").unwrap();
    let arg2 = v8::Integer::new(scope, 2);
    let value = function
      .call(scope, recv, &[arg1.into(), arg2.into()])
      .unwrap();
    let value_str = value.to_string(scope).unwrap();
    let rust_str = value_str.to_rust_string_lossy(scope);
    assert_eq!(rust_str, "Hello callback!".to_string());

    // create function without a template from a raw ptr
    let function = v8::Function::new_raw(scope, fn_callback2.map_fn_to())
      .expect("Unable to create function");
    let arg1 = v8::String::new(scope, "arg1").unwrap();
    let arg2 = v8::Integer::new(scope, 2);
    let value = function
      .call(scope, recv, &[arg1.into(), arg2.into()])
      .unwrap();
    let value_str = value.to_string(scope).unwrap();
    let rust_str = value_str.to_rust_string_lossy(scope);
    assert_eq!(rust_str, "Hello callback!".to_string());

    // create a function with associated data
    let true_data = v8::Boolean::new(scope, true);
    let function = v8::Function::builder(data_is_true_callback)
      .data(true_data.into())
      .build(scope)
      .expect("Unable to create function with data");
    let value = function
      .call(scope, recv, &[])
      .expect("Function call failed");
    assert!(value.is_undefined());

    // create a function with associated data from a raw ptr
    let true_data = v8::Boolean::new(scope, true);
    let function = v8::Function::builder_raw(data_is_true_callback.map_fn_to())
      .data(true_data.into())
      .build(scope)
      .expect("Unable to create function with data");
    let value = function
      .call(scope, recv, &[])
      .expect("Function call failed");
    assert!(value.is_undefined());

    // create a prototype-less function that throws on new
    let function = v8::Function::builder(fn_callback)
      .length(42)
      .constructor_behavior(v8::ConstructorBehavior::Throw)
      .build(scope)
      .unwrap();
    let name = v8::String::new(scope, "f").unwrap();
    global.set(scope, name.into(), function.into()).unwrap();
    let result = eval(scope, "f.length").unwrap();
    assert_eq!(42, result.integer_value(scope).unwrap());
    let result = eval(scope, "f.prototype").unwrap();
    assert!(result.is_undefined());
    assert!(eval(scope, "new f()").is_none()); // throws

    let function = v8::Function::builder(fn_callback_new).build(scope).unwrap();
    let name = v8::String::new(scope, "f2").unwrap();
    global.set(scope, name.into(), function.into()).unwrap();
    let f2: v8::Local<v8::Object> =
      eval(scope, "new f2()").unwrap().try_into().unwrap();
    let key = v8::String::new(scope, "works").unwrap();
    let value = f2.get(scope, key.into()).unwrap();
    assert!(value.is_boolean());
    assert!(value.boolean_value(scope));
  }

  {
    let root_scope = pin!(v8::HandleScope::new(isolate));
    let mut root_scope = root_scope.init();
    let context = v8::Context::new(&root_scope, Default::default());
    let mut scope = v8::ContextScope::new(&mut root_scope, context);

    let function: v8::Local<v8::Function> =
      eval(&mut scope, "function a() { return 1; }; a")
        .unwrap()
        .try_into()
        .unwrap();

    let recv = v8::undefined(&scope).into();
    let ret = function
      .call_with_context(&scope, context, recv, &[])
      .unwrap();
    let integer: v8::Local<v8::Integer> = ret.try_into().unwrap();
    let scope = v8::ContextScope::new(&mut scope, context);
    assert_eq!(integer.int32_value(&scope).unwrap(), 1);
  }
}

#[test]
fn function_column_and_line_numbers() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let mut source = mock_source(
      scope,
      "google.com",
      r#"export function f(a, b) {
  return a;
}

export function anotherFunctionG(a, b) {
  return b;
}"#,
    );
    let module =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    let result =
      module.instantiate_module(scope, unexpected_module_resolve_callback);
    assert!(result.is_some());
    module.evaluate(scope).unwrap();
    assert_eq!(v8::ModuleStatus::Evaluated, module.get_status());

    let namespace = module.get_module_namespace();
    assert!(namespace.is_module_namespace_object());
    let namespace_obj = namespace.to_object(scope).unwrap();

    let f_str = v8::String::new(scope, "f").unwrap();
    let f_function_obj: v8::Local<v8::Function> = namespace_obj
      .get(scope, f_str.into())
      .unwrap()
      .try_into()
      .unwrap();
    // The column number is zero-indexed and indicates the position of the end of the name.
    assert_eq!(f_function_obj.get_script_column_number(), Some(17));
    // The line number is zero-indexed as well.
    assert_eq!(f_function_obj.get_script_line_number(), Some(0));

    let g_str = v8::String::new(scope, "anotherFunctionG").unwrap();
    let g_function_obj: v8::Local<v8::Function> = namespace_obj
      .get(scope, g_str.into())
      .unwrap()
      .try_into()
      .unwrap();
    assert_eq!(g_function_obj.get_script_column_number(), Some(32));
    assert_eq!(g_function_obj.get_script_line_number(), Some(4));

    let fn_template = v8::FunctionTemplate::new(scope, fn_callback);
    let function = fn_template
      .get_function(scope)
      .expect("Unable to create function");
    assert_eq!(function.get_script_column_number(), None);
    assert_eq!(function.get_script_line_number(), None);
  }
}

#[test]
fn function_script_origin_and_id() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let mut num_cases = 10;
  let mut prev_id = None;
  while num_cases > 0 {
    let resource_name = format!("google.com/{num_cases}");
    let mut source = mock_source(
      scope,
      resource_name.as_str(), // make sure each source has a different resource name
      r#"export function f(a, b) {
          return a;
        }

        export function anotherFunctionG(a, b) {
          return b;
        }"#,
    );
    let module =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    let result =
      module.instantiate_module(scope, unexpected_module_resolve_callback);
    assert!(result.is_some());
    module.evaluate(scope).unwrap();
    assert_eq!(v8::ModuleStatus::Evaluated, module.get_status());

    let namespace = module.get_module_namespace();
    assert!(namespace.is_module_namespace_object());
    let namespace_obj = namespace.to_object(scope).unwrap();

    let f_str = v8::String::new(scope, "f").unwrap();
    let f_function_obj: v8::Local<v8::Function> = namespace_obj
      .get(scope, f_str.into())
      .unwrap()
      .try_into()
      .unwrap();

    // Modules with different resource names will have incrementing script IDs
    // but the script ID of the first module is a V8 internal, so should not
    // be depended on.
    // See https://groups.google.com/g/v8-users/c/iEfceRohiy8 for more discussion.
    let script_id = f_function_obj.script_id();
    assert!(f_function_obj.script_id() > 0);

    if let Some(id) = prev_id {
      assert_eq!(script_id, id + 1);
      assert_eq!(
        script_id,
        f_function_obj.get_script_origin(scope).script_id(),
      );
    }
    prev_id = Some(script_id);

    // Verify source map URL matches
    assert_eq!(
      "source_map_url",
      f_function_obj
        .get_script_origin(scope)
        .source_map_url()
        .unwrap()
        .to_rust_string_lossy(scope)
    );

    // Verify resource name matches in script origin
    let resource_name_val =
      f_function_obj.get_script_origin(scope).resource_name();
    assert!(resource_name_val.is_some());
    assert_eq!(
      resource_name_val.unwrap().to_rust_string_lossy(scope),
      resource_name
    );

    num_cases -= 1;
  }
}

#[test]
fn constructor() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let global = context.global(scope);
    let array_name = v8::String::new(scope, "Array").unwrap();
    let array_constructor = global.get(scope, array_name.into()).unwrap();
    let array_constructor =
      v8::Local::<v8::Function>::try_from(array_constructor).unwrap();
    let array = array_constructor.new_instance(scope, &[]).unwrap();
    v8::Local::<v8::Array>::try_from(array).unwrap();
  }
}

extern "C" fn promise_reject_callback(msg: v8::PromiseRejectMessage) {
  v8::callback_scope!(unsafe scope, &msg);
  let event = msg.get_event();
  assert_eq!(event, v8::PromiseRejectEvent::PromiseRejectWithNoHandler);
  let promise = msg.get_promise();
  assert_eq!(promise.state(), v8::PromiseState::Rejected);
  let value = msg.get_value().unwrap();
  {
    v8::scope!(let scope, scope);

    let value_str = value.to_rust_string_lossy(scope);
    assert_eq!(value_str, "promise rejected".to_string());
  }
}

#[test]
fn set_promise_reject_callback() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  isolate.set_promise_reject_callback(promise_reject_callback);
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let resolver = v8::PromiseResolver::new(scope).unwrap();
    let value = v8::String::new(scope, "promise rejected").unwrap();
    resolver.reject(scope, value.into());
  }
}

#[test]
fn promise_reject_callback_no_value() {
  extern "C" fn promise_reject_callback(m: v8::PromiseRejectMessage) {
    use v8::PromiseRejectEvent::*;
    let value = m.get_value();
    match m.get_event() {
      PromiseHandlerAddedAfterReject => assert!(value.is_none()),
      PromiseRejectWithNoHandler => assert!(value.is_some()),
      _ => unreachable!(),
    };
  }
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  isolate.set_promise_reject_callback(promise_reject_callback);
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = r#"
      function kaboom(resolve, reject) {
        throw new Error("kaboom");
      }
      new Promise(kaboom).then(_ => {});
    "#;
    eval(scope, source).unwrap();
  }
}

#[test]
#[allow(clippy::clone_on_copy)]
fn promise_hook() {
  extern "C" fn hook(
    type_: v8::PromiseHookType,
    promise: v8::Local<v8::Promise>,
    _parent: v8::Local<v8::Value>,
  ) {
    // Check that PromiseHookType implements Clone and PartialEq.
    _ = type_.clone() == v8::PromiseHookType::Init;

    v8::callback_scope!(unsafe scope, promise);
    let context = promise.get_creation_context(scope).unwrap();
    let scope = &mut v8::ContextScope::new(scope, context);
    let global = context.global(scope);
    let name = v8::String::new(scope, "hook").unwrap();
    let func = global.get(scope, name.into()).unwrap();
    let func = v8::Local::<v8::Function>::try_from(func).unwrap();
    let args = &[v8::Integer::new(scope, type_ as i32).into(), promise.into()];
    func.call(scope, global.into(), args).unwrap();
  }
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  isolate.set_promise_hook(hook);
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = r#"
      var promises = new Set();
      function hook(type, promise) {
        if (type === /* Init    */ 0) promises.add(promise);
        if (type === /* Resolve */ 1) promises.delete(promise);
      }
      function expect(expected, actual = promises.size) {
        if (actual !== expected) throw `expected ${expected}, actual ${actual}`;
      }
      expect(0);
      new Promise(resolve => {
        expect(1);
        resolve();
        expect(0);
      });
      expect(0);
      new Promise(() => {});
      expect(1);
      promises.values().next().value
    "#;
    let promise = eval(scope, source).unwrap();
    let promise = v8::Local::<v8::Promise>::try_from(promise).unwrap();
    assert!(!promise.has_handler());
    assert_eq!(promise.state(), v8::PromiseState::Pending);
  }
}

#[test]
fn context_get_extras_binding_object() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let extras_binding = context.get_extras_binding_object(scope);
    assert!(extras_binding.is_object());

    // Disabled for now because patch doesn't apply cleanly on v8 12.0
    // // Verify that Deno specific APIs are available on the extras object.
    // for builtin_name in &["fromUtf8", "toUtf8", "isOneByte"] {
    //   let name = v8::String::new(scope, builtin_name).unwrap();
    //   let value = extras_binding.get(scope, name.into()).unwrap();
    //   assert!(value.is_function());
    // }
  }
}

#[test]
fn context_promise_hooks() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let init_hook = v8::Local::<v8::Function>::try_from(
      eval(
        scope,
        r#"
      globalThis.promises = new Set();
      function initHook(promise) {
        promises.add(promise);
      }
      initHook;
    "#,
      )
      .unwrap(),
    )
    .unwrap();
    let before_hook = v8::Local::<v8::Function>::try_from(
      eval(
        scope,
        r#"
      globalThis.promiseStack = [];
      function beforeHook(promise) {
        promiseStack.push(promise);
      }
      beforeHook;
    "#,
      )
      .unwrap(),
    )
    .unwrap();
    let after_hook = v8::Local::<v8::Function>::try_from(
      eval(
        scope,
        r#"
      function afterHook(promise) {
        const it = promiseStack.pop();
        if (it !== promise) throw new Error("unexpected promise");
      }
      afterHook;
    "#,
      )
      .unwrap(),
    )
    .unwrap();
    let resolve_hook = v8::Local::<v8::Function>::try_from(
      eval(
        scope,
        r#"
      function resolveHook(promise) {
        promises.delete(promise);
      }
      resolveHook;
    "#,
      )
      .unwrap(),
    )
    .unwrap();
    scope.set_promise_hooks(
      Some(init_hook),
      Some(before_hook),
      Some(after_hook),
      Some(resolve_hook),
    );

    let source = r#"
      function expect(expected, actual = promises.size) {
        if (actual !== expected) throw `expected ${expected}, actual ${actual}`;
      }
      expect(0);
      var p = new Promise(resolve => {
        expect(1);
        resolve();
        expect(0);
      });
      expect(0);
      new Promise(() => {});
      expect(1);

      expect(0, promiseStack.length);
      p.then(() => {
        expect(1, promiseStack.length);
      });
      promises.values().next().value
    "#;
    let promise = eval(scope, source).unwrap();
    let promise = v8::Local::<v8::Promise>::try_from(promise).unwrap();
    assert!(!promise.has_handler());
    assert_eq!(promise.state(), v8::PromiseState::Pending);

    scope.perform_microtask_checkpoint();
    let _ = eval(
      scope,
      r#"
      expect(0, promiseStack.length);
    "#,
    )
    .unwrap();
  }
}

#[test]
fn context_promise_hooks_partial() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let init_hook = v8::Local::<v8::Function>::try_from(
      eval(
        scope,
        r#"
      globalThis.promises = new Set();
      function initHook(promise) {
        promises.add(promise);
      }
      initHook;
    "#,
      )
      .unwrap(),
    )
    .unwrap();
    let before_hook = v8::Local::<v8::Function>::try_from(
      eval(
        scope,
        r#"
      globalThis.promiseStack = [];
      function beforeHook(promise) {
        promiseStack.push(promise);
      }
      beforeHook;
    "#,
      )
      .unwrap(),
    )
    .unwrap();
    scope.set_promise_hooks(Some(init_hook), Some(before_hook), None, None);

    let source = r#"
      function expect(expected, actual = promises.size) {
        if (actual !== expected) throw `expected ${expected}, actual ${actual}`;
      }
      expect(0);
      var p = new Promise(resolve => {
        expect(1);
        resolve();
        expect(1);
      });
      expect(1);
      new Promise(() => {});
      expect(2);

      expect(0, promiseStack.length);
      p.then(() => {
        expect(1, promiseStack.length);
      });
      promises.values().next().value
    "#;
    let promise = eval(scope, source).unwrap();
    let promise = v8::Local::<v8::Promise>::try_from(promise).unwrap();
    assert!(promise.has_handler());
    assert_eq!(promise.state(), v8::PromiseState::Fulfilled);

    scope.perform_microtask_checkpoint();
    let _ = eval(
      scope,
      r#"
      expect(1, promiseStack.length);
    "#,
    )
    .unwrap();
  }
}

#[test]
fn security_token() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    // Define a variable in the parent context
    let global = {
      let global = context.global(scope);
      let variable_key = v8::String::new(scope, "variable").unwrap();
      let variable_value = v8::String::new(scope, "value").unwrap();
      global.set(scope, variable_key.into(), variable_value.into());
      v8::Global::new(scope, global)
    };
    // This code will try to access the variable defined in the parent context
    let source = r#"
      if (variable !== 'value') {
        throw new Error('Expected variable to be value');
      }
    "#;

    let templ = v8::ObjectTemplate::new(scope);
    let global = v8::Local::new(scope, global);
    templ.set_named_property_handler(
      v8::NamedPropertyHandlerConfiguration::new()
        // NON_MASKING so the interceptor only fires for properties that are
        // absent on the global (here just `variable`). Without it the handler
        // would also intercept lookups of built-in globals, including those
        // V8 performs while bootstrapping the context: since V8 15 shipped
        // `Atomics.pause`, `Genesis::InitializeGlobal_js_atomics_pause` does a
        // `GetProperty(global, "Atomics")` during context creation. A masking
        // handler answers that with the *parent's* `Atomics` (which already
        // has `pause`), so V8 reinstalls `pause` and aborts with a duplicate
        // descriptor CHECK. NON_MASKING skips already-present properties and
        // avoids the collision while preserving what this test exercises.
        .flags(v8::PropertyHandlerFlags::NON_MASKING)
        .getter(
          |scope: &mut v8::PinScope,
           key: v8::Local<v8::Name>,
           args: v8::PropertyCallbackArguments,
           mut rv: v8::ReturnValue<v8::Value>| {
            let obj = v8::Local::<v8::Object>::try_from(args.data()).unwrap();
            if let Some(val) = obj.get(scope, key.into()) {
              rv.set(val);
              v8::Intercepted::kYes
            } else {
              v8::Intercepted::kNo
            }
          },
        )
        .data(global.into()),
    );

    // Creates a child context
    {
      let security_token = context.get_security_token(scope);
      let child_context = v8::Context::new(
        scope,
        v8::ContextOptions {
          global_template: Some(templ),
          ..Default::default()
        },
      );
      // Without the security context, the variable can not be shared
      child_context.set_security_token(security_token);
      let child_scope = &mut v8::ContextScope::new(scope, child_context);
      v8::tc_scope!(let try_catch, child_scope);

      let result = eval(try_catch, source);
      assert!(!try_catch.has_caught());
      assert!(result.unwrap().is_undefined());
    }

    // Runs the same code but without the security token, it should fail
    {
      let child_context = v8::Context::new(
        scope,
        v8::ContextOptions {
          global_template: Some(templ),
          ..Default::default()
        },
      );
      let child_scope = &mut v8::ContextScope::new(scope, child_context);
      v8::tc_scope!(let try_catch, child_scope);

      let result = eval(try_catch, source);
      assert!(try_catch.has_caught());
      let exc = try_catch.exception().unwrap();
      let exc = exc.to_string(try_catch).unwrap();
      let exc = exc.to_rust_string_lossy(try_catch);
      assert!(exc.contains("no access"));
      assert!(result.is_none());
    }
  }
}

#[test]
fn context_with_object_template() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  static CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

  fn definer<'s>(
    _scope: &mut v8::PinScope<'s, '_>,
    _key: v8::Local<'s, v8::Name>,
    _descriptor: &v8::PropertyDescriptor,
    _args: v8::PropertyCallbackArguments<'s>,
    _rv: v8::ReturnValue<v8::Boolean>,
  ) -> v8::Intercepted {
    CALLS.lock().unwrap().push("definer".to_string());
    v8::Intercepted::kNo
  }

  pub fn setter<'s>(
    _scope: &mut v8::PinScope<'s, '_>,
    _key: v8::Local<'s, v8::Name>,
    _value: v8::Local<'s, v8::Value>,
    _args: v8::PropertyCallbackArguments<'s>,
    _rv: v8::ReturnValue<v8::Boolean>,
  ) -> v8::Intercepted {
    CALLS.lock().unwrap().push("setter".to_string());
    v8::Intercepted::kNo
  }

  {
    v8::scope!(let scope, isolate);

    let object_template = v8::ObjectTemplate::new(scope);
    let mut config = v8::NamedPropertyHandlerConfiguration::new().flags(
      v8::PropertyHandlerFlags::NON_MASKING
        | v8::PropertyHandlerFlags::HAS_NO_SIDE_EFFECT,
    );
    config = config.definer_raw(definer.map_fn_to());
    config = config.setter_raw(setter.map_fn_to());
    object_template.set_named_property_handler(config);
    let context = v8::Context::new(
      scope,
      v8::ContextOptions {
        global_template: Some(object_template),
        ..Default::default()
      },
    );
    let scope = &mut v8::ContextScope::new(scope, context);
    eval(scope, r#"Object.defineProperty(globalThis, 'key', { value: 9, enumerable: true, configurable: true, writable: true })"#).unwrap();
    let calls_set = CALLS
      .lock()
      .unwrap()
      .clone()
      .into_iter()
      .collect::<HashSet<String>>();
    assert!(calls_set.contains("setter"));
    assert!(calls_set.contains("definer"));
  }
}

#[test]
fn allow_code_generation_from_strings() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    // The code generation is allowed by default
    assert!(context.is_code_generation_from_strings_allowed());
    // This code will try to use generation from strings
    let source = r#"
     eval("const i = 1; i")
    "#;
    {
      let scope = &mut v8::ContextScope::new(scope, context);

      v8::tc_scope!(let try_catch, scope);

      let result = eval(try_catch, source).unwrap();
      let expected = v8::Integer::new(try_catch, 1);
      assert!(expected.strict_equals(result));
      assert!(!try_catch.has_caught());
    }
    context.set_allow_generation_from_strings(false);
    assert!(!context.is_code_generation_from_strings_allowed());
    {
      let scope = &mut v8::ContextScope::new(scope, context);

      v8::tc_scope!(let try_catch, scope);

      let result = eval(try_catch, source);
      assert!(try_catch.has_caught());
      let exc = try_catch.exception().unwrap();
      let exc = exc.to_string(try_catch).unwrap();
      let exc = exc.to_rust_string_lossy(try_catch);
      assert!(
        exc
          .contains("Code generation from strings disallowed for this context")
      );
      assert!(result.is_none());
    }
  }
}

#[test]
fn allow_atomics_wait() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  for allow in &[false, true, false] {
    let allow = *allow;
    isolate.set_allow_atomics_wait(allow);
    {
      v8::scope!(let scope, isolate);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      let source = r#"
        const b = new SharedArrayBuffer(4);
        const a = new Int32Array(b);
        "timed-out" === Atomics.wait(a, 0, 0, 1);
      "#;
      v8::tc_scope!(let try_catch, scope);

      let result = eval(try_catch, source);
      if allow {
        assert!(!try_catch.has_caught());
        assert!(result.unwrap().is_true());
      } else {
        assert!(try_catch.has_caught());
        let exc = try_catch.exception().unwrap();
        let exc = exc.to_string(try_catch).unwrap();
        let exc = exc.to_rust_string_lossy(try_catch);
        assert!(exc.contains("Atomics.wait cannot be called in this context"));
      }
    }
  }
}

#[test]
fn date_time_configuration_change_notification() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  isolate
    .date_time_configuration_change_notification(v8::TimeZoneDetection::Skip);
  isolate.date_time_configuration_change_notification(
    v8::TimeZoneDetection::Redetect,
  );
}

fn mock_script_origin<'s>(
  scope: &mut v8::PinScope<'s, '_>,
  resource_name_: &str,
) -> v8::ScriptOrigin<'s> {
  let resource_name = v8::String::new(scope, resource_name_).unwrap();
  let resource_line_offset = 0;
  let resource_column_offset = 0;
  let resource_is_shared_cross_origin = true;
  let script_id = 123;
  let source_map_url = v8::String::new(scope, "source_map_url").unwrap();
  let resource_is_opaque = true;
  let is_wasm = false;
  let is_module = true;
  v8::ScriptOrigin::new(
    scope,
    resource_name.into(),
    resource_line_offset,
    resource_column_offset,
    resource_is_shared_cross_origin,
    script_id,
    Some(source_map_url.into()),
    resource_is_opaque,
    is_wasm,
    is_module,
    None,
  )
}

fn mock_source(
  scope: &mut v8::PinScope,
  resource_name: &str,
  source: &str,
) -> v8::script_compiler::Source {
  let source_str = v8::String::new(scope, source).unwrap();
  let script_origin = mock_script_origin(scope, resource_name);
  v8::script_compiler::Source::new(source_str, Some(&script_origin))
}

#[test]
fn script_compiler_source() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  isolate.set_promise_reject_callback(promise_reject_callback);
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let source = "1+2";
    let script_origin = mock_script_origin(scope, "foo.js");
    let mut source = v8::script_compiler::Source::new(
      v8::String::new(scope, source).unwrap(),
      Some(&script_origin),
    );

    assert!(source.get_cached_data().is_none());

    let result = v8::script_compiler::compile_module(scope, &mut source);
    assert!(result.is_some());
  }
}

#[test]
fn module_instantiation_failures1() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let source_text = v8::String::new(
      scope,
      "import './foo.js';\n\
       export {} from './bar.js';",
    )
    .unwrap();
    let origin = mock_script_origin(scope, "foo.js");
    let mut source =
      v8::script_compiler::Source::new(source_text, Some(&origin));

    let module =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    assert_eq!(v8::ModuleStatus::Uninstantiated, module.get_status());
    let module_requests = module.get_module_requests();
    assert_eq!(2, module_requests.length());
    assert!(module.script_id().is_some());

    let mr1 = v8::Local::<v8::ModuleRequest>::try_from(
      module_requests.get(scope, 0).unwrap(),
    )
    .unwrap();
    assert_eq!("./foo.js", mr1.get_specifier().to_rust_string_lossy(scope));
    assert_eq!(v8::ModuleImportPhase::kEvaluation, mr1.get_phase());
    let loc = module.source_offset_to_location(mr1.get_source_offset());
    assert_eq!(0, loc.get_line_number());
    assert_eq!(7, loc.get_column_number());
    assert_eq!(0, mr1.get_import_attributes().length());

    let mr2 = v8::Local::<v8::ModuleRequest>::try_from(
      module_requests.get(scope, 1).unwrap(),
    )
    .unwrap();
    assert_eq!("./bar.js", mr2.get_specifier().to_rust_string_lossy(scope));
    assert_eq!(v8::ModuleImportPhase::kEvaluation, mr1.get_phase());
    let loc = module.source_offset_to_location(mr2.get_source_offset());
    assert_eq!(1, loc.get_line_number());
    assert_eq!(15, loc.get_column_number());
    assert_eq!(0, mr2.get_import_attributes().length());

    // Instantiation should fail.
    {
      v8::tc_scope!(let tc, scope);

      fn resolve_callback<'s>(
        context: v8::Local<'s, v8::Context>,
        _specifier: v8::Local<'s, v8::String>,
        _import_attributes: v8::Local<'s, v8::FixedArray>,
        _referrer: v8::Local<'s, v8::Module>,
      ) -> Option<v8::Local<'s, v8::Module>> {
        v8::callback_scope!(unsafe scope, context);
        v8::scope!(let scope, scope);

        let e = v8::String::new(scope, "boom").unwrap();
        scope.throw_exception(e.into());
        None
      }
      let result = module.instantiate_module(tc, resolve_callback);
      assert!(result.is_none());
      assert!(tc.has_caught());
      assert!(
        tc.exception()
          .unwrap()
          .strict_equals(v8::String::new(tc, "boom").unwrap().into())
      );
      assert_eq!(v8::ModuleStatus::Uninstantiated, module.get_status());
    }
  }
}

// Clippy thinks the return value doesn't need to be an Option, it's unaware
// of the mapping that MapFnFrom<F> does for ResolveModuleCallback.
#[allow(clippy::unnecessary_wraps)]
fn compile_specifier_as_module_resolve_callback<'s>(
  context: v8::Local<'s, v8::Context>,
  specifier: v8::Local<'s, v8::String>,
  _import_attributes: v8::Local<'s, v8::FixedArray>,
  _referrer: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
  v8::callback_scope!(unsafe scope, context);
  let origin = mock_script_origin(scope, "module.js");
  let mut source = v8::script_compiler::Source::new(specifier, Some(&origin));
  let module = v8::script_compiler::compile_module(scope, &mut source).unwrap();
  Some(module)
}

#[test]
fn module_evaluation() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let source_text = v8::String::new(
      scope,
      "import 'Object.expando = 5';\n\
       import 'Object.expando *= 2';",
    )
    .unwrap();
    let origin = mock_script_origin(scope, "foo.js");
    let mut source =
      v8::script_compiler::Source::new(source_text, Some(&origin));

    let module =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    assert!(module.script_id().is_some());
    assert!(module.is_source_text_module());
    assert!(!module.is_synthetic_module());
    assert_eq!(v8::ModuleStatus::Uninstantiated, module.get_status());
    module.hash(&mut DefaultHasher::new()); // Should not crash.

    let result = module
      .instantiate_module(scope, compile_specifier_as_module_resolve_callback);
    assert!(result.unwrap());
    assert_eq!(v8::ModuleStatus::Instantiated, module.get_status());

    let result = module.evaluate(scope);
    assert!(result.is_some());
    assert_eq!(v8::ModuleStatus::Evaluated, module.get_status());

    let result = eval(scope, "Object.expando").unwrap();
    assert!(result.is_number());
    let expected = v8::Number::new(scope, 10.);
    assert!(result.strict_equals(expected.into()));
  }
}

#[test]
fn module_stalled_top_level_await() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let source_text =
      v8::String::new(scope, "await new Promise((_resolve, _reject) => {});")
        .unwrap();
    let origin = mock_script_origin(scope, "foo.js");
    let mut source =
      v8::script_compiler::Source::new(source_text, Some(&origin));

    let module =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    assert!(module.script_id().is_some());
    assert!(module.is_source_text_module());
    assert!(!module.is_synthetic_module());
    assert_eq!(v8::ModuleStatus::Uninstantiated, module.get_status());
    module.hash(&mut DefaultHasher::new()); // Should not crash.

    let result = module
      .instantiate_module(scope, compile_specifier_as_module_resolve_callback);
    assert!(result.unwrap());
    assert_eq!(v8::ModuleStatus::Instantiated, module.get_status());
    assert!(module.is_graph_async());

    let result = module.evaluate(scope);
    assert!(result.is_some());
    assert_eq!(v8::ModuleStatus::Evaluated, module.get_status());

    let promise: v8::Local<v8::Promise> = result.unwrap().try_into().unwrap();
    scope.perform_microtask_checkpoint();
    assert_eq!(promise.state(), v8::PromiseState::Pending);
    let stalled = module.get_stalled_top_level_await_message(scope);
    assert_eq!(stalled.len(), 1);
    let (_module, message) = stalled[0];
    let message_str = message.get(scope);
    assert_eq!(
      message_str.to_rust_string_lossy(scope),
      "Top-level await promise never resolved"
    );
    assert_eq!(Some(1), message.get_line_number(scope));
    assert_eq!(
      message
        .get_script_resource_name(scope)
        .unwrap()
        .to_rust_string_lossy(scope),
      "foo.js"
    );
    assert_eq!(
      message
        .get_source_line(scope)
        .unwrap()
        .to_rust_string_lossy(scope),
      "await new Promise((_resolve, _reject) => {});"
    );
  }
}

#[test]
fn module_has_top_level_await() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let origin = mock_script_origin(scope, "foo.js");

    // Unlike IsGraphAsync, this is a property of the module alone, so it
    // answers before the module has been instantiated.
    let source_text =
      v8::String::new(scope, "await Promise.resolve();").unwrap();
    let mut source =
      v8::script_compiler::Source::new(source_text, Some(&origin));
    let module =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    assert_eq!(v8::ModuleStatus::Uninstantiated, module.get_status());
    assert!(module.has_top_level_await());

    // A module that merely imports one is an async *graph*, but has no
    // top-level await of its own. The resolve callback compiles the specifier
    // itself as the dependency's source.
    let source_text =
      v8::String::new(scope, "import \"await Promise.resolve();\";").unwrap();
    let mut source =
      v8::script_compiler::Source::new(source_text, Some(&origin));
    let importer =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    assert!(!importer.has_top_level_await());

    importer
      .instantiate_module(scope, compile_specifier_as_module_resolve_callback)
      .unwrap();
    assert!(importer.is_graph_async());
    assert!(!importer.has_top_level_await());
  }
}

#[test]
fn import_attributes() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  // Clippy thinks the return value doesn't need to be an Option, it's unaware
  // of the mapping that MapFnFrom<F> does for ResolveModuleCallback.
  #[allow(clippy::unnecessary_wraps)]
  fn module_resolve_callback<'s>(
    context: v8::Local<'s, v8::Context>,
    _specifier: v8::Local<'s, v8::String>,
    import_attributes: v8::Local<'s, v8::FixedArray>,
    _referrer: v8::Local<'s, v8::Module>,
  ) -> Option<v8::Local<'s, v8::Module>> {
    v8::callback_scope!(unsafe scope, context);

    // "type" keyword, value and source offset of assertion
    assert_eq!(import_attributes.length(), 3);
    let assert1 = import_attributes.get(scope, 0).unwrap();
    let assert1_val = v8::Local::<v8::Value>::try_from(assert1).unwrap();
    assert_eq!(assert1_val.to_rust_string_lossy(scope), "type");
    let assert2 = import_attributes.get(scope, 1).unwrap();
    let assert2_val = v8::Local::<v8::Value>::try_from(assert2).unwrap();
    assert_eq!(assert2_val.to_rust_string_lossy(scope), "json");
    let assert3 = import_attributes.get(scope, 2).unwrap();
    let assert3_val = v8::Local::<v8::Value>::try_from(assert3).unwrap();
    assert_eq!(assert3_val.to_rust_string_lossy(scope), "25");

    let origin = mock_script_origin(scope, "module.js");
    let src = v8::String::new(scope, "export const a = 'a';").unwrap();
    let mut source = v8::script_compiler::Source::new(src, Some(&origin));
    let module =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    Some(module)
  }

  fn dynamic_import_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _host_defined_options: v8::Local<'s, v8::Data>,
    _resource_name: v8::Local<'s, v8::Value>,
    _specifier: v8::Local<'s, v8::String>,
    import_attributes: v8::Local<'s, v8::FixedArray>,
  ) -> Option<v8::Local<'s, v8::Promise>> {
    // "type" keyword, value
    assert_eq!(import_attributes.length(), 2);
    let assert1 = import_attributes.get(scope, 0).unwrap();
    let assert1_val = v8::Local::<v8::Value>::try_from(assert1).unwrap();
    assert_eq!(assert1_val.to_rust_string_lossy(scope), "type");
    let assert2 = import_attributes.get(scope, 1).unwrap();
    let assert2_val = v8::Local::<v8::Value>::try_from(assert2).unwrap();
    assert_eq!(assert2_val.to_rust_string_lossy(scope), "json");
    None
  }
  isolate.set_host_import_module_dynamically_callback(dynamic_import_cb);

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let source_text = v8::String::new(
      scope,
      "import 'foo.json' with { type: \"json\" };\n\
        import('foo.json', { with: { type: 'json' } });",
    )
    .unwrap();
    let origin = mock_script_origin(scope, "foo.js");
    let mut source =
      v8::script_compiler::Source::new(source_text, Some(&origin));

    let module =
      v8::script_compiler::compile_module(scope, &mut source).unwrap();
    assert!(module.script_id().is_some());
    assert!(module.is_source_text_module());
    assert!(!module.is_synthetic_module());
    assert_eq!(v8::ModuleStatus::Uninstantiated, module.get_status());
    module.hash(&mut DefaultHasher::new()); // Should not crash.

    let result = module.instantiate_module(scope, module_resolve_callback);
    assert!(result.unwrap());
    assert_eq!(v8::ModuleStatus::Instantiated, module.get_status());
  }
}

#[test]
fn primitive_array() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let length = 3;
    let array = v8::PrimitiveArray::new(scope, length);
    assert_eq!(length, array.length());

    for i in 0..length {
      let item = array.get(scope, i);
      assert!(item.is_undefined());
    }

    let string = v8::String::new(scope, "test").unwrap();
    array.set(scope, 1, string.into());
    assert!(array.get(scope, 0).is_undefined());
    assert!(array.get(scope, 1).is_string());

    let num = v8::Number::new(scope, 0.42);
    array.set(scope, 2, num.into());
    assert!(array.get(scope, 0).is_undefined());
    assert!(array.get(scope, 1).is_string());
    assert!(array.get(scope, 2).is_number());
  }
}

#[test]
fn equality() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    assert!(
      v8::String::new(scope, "a")
        .unwrap()
        .strict_equals(v8::String::new(scope, "a").unwrap().into())
    );
    assert!(
      !v8::String::new(scope, "a")
        .unwrap()
        .strict_equals(v8::String::new(scope, "b").unwrap().into())
    );

    assert!(
      v8::String::new(scope, "a")
        .unwrap()
        .same_value(v8::String::new(scope, "a").unwrap().into())
    );
    assert!(
      !v8::String::new(scope, "a")
        .unwrap()
        .same_value(v8::String::new(scope, "b").unwrap().into())
    );
  }
}

#[test]
#[allow(clippy::eq_op)]
fn equality_edge_cases() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let pos_zero = eval(scope, "0").unwrap();
  let neg_zero = eval(scope, "-0").unwrap();
  let nan = eval(scope, "NaN").unwrap();

  assert!(pos_zero == pos_zero);
  assert!(pos_zero.same_value(pos_zero));
  assert!(pos_zero.same_value_zero(pos_zero));
  assert!(pos_zero.strict_equals(pos_zero));
  assert_eq!(pos_zero.get_hash(), pos_zero.get_hash());

  assert!(neg_zero == neg_zero);
  assert!(neg_zero.same_value(neg_zero));
  assert!(neg_zero.same_value_zero(neg_zero));
  assert!(neg_zero.strict_equals(neg_zero));
  assert_eq!(neg_zero.get_hash(), neg_zero.get_hash());

  assert!(pos_zero == neg_zero);
  assert!(!pos_zero.same_value(neg_zero));
  assert!(pos_zero.same_value_zero(neg_zero));
  assert!(pos_zero.strict_equals(neg_zero));
  assert_eq!(pos_zero.get_hash(), neg_zero.get_hash());

  assert!(neg_zero == pos_zero);
  assert!(!neg_zero.same_value(pos_zero));
  assert!(neg_zero.same_value_zero(pos_zero));
  assert!(neg_zero.strict_equals(pos_zero));
  assert_eq!(neg_zero.get_hash(), pos_zero.get_hash());

  assert!(nan == nan);
  assert!(nan.same_value(nan));
  assert!(nan.same_value_zero(nan));
  assert!(!nan.strict_equals(nan));
  assert_eq!(nan.get_hash(), nan.get_hash());

  assert!(nan != pos_zero);
  assert!(!nan.same_value(pos_zero));
  assert!(!nan.same_value_zero(pos_zero));
  assert!(!nan.strict_equals(pos_zero));

  assert!(neg_zero != nan);
  assert!(!neg_zero.same_value(nan));
  assert!(!neg_zero.same_value_zero(nan));
  assert!(!neg_zero.strict_equals(nan));
}

#[test]
#[allow(clippy::mutable_key_type)]
fn get_hash() {
  use std::collections::HashMap;
  use std::collections::HashSet;
  use std::iter::once;

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // Note: the set with hashes and the collition counter is used below in both
  // the 'primitives' and the 'objects' section.
  let mut hashes = HashSet::new();
  let mut collision_count = 0;

  let mut get_primitives = || -> v8::Local<v8::Array> {
    eval(
      scope,
      r#"[
        undefined,
        null,
        false,
        true,
        0,
        123,
        12345e67,
        123456789012345678901234567890123456789012345678901234567890n,
        NaN,
        -Infinity,
        "",
        "hello metaverse!",
        Symbol.isConcatSpreadable
      ]"#,
    )
    .unwrap()
    .try_into()
    .unwrap()
  };

  let primitives1 = get_primitives();
  let primitives2 = get_primitives();

  let len = primitives1.length();
  assert!(len > 10);
  assert_eq!(len, primitives2.length());

  let mut name_count = 0;

  for i in 0..len {
    let pri1 = primitives1.get_index(scope, i).unwrap();
    let pri2 = primitives2.get_index(scope, i).unwrap();
    let hash = pri1.get_hash();
    assert_eq!(hash, pri2.get_hash());
    if let Ok(name) = v8::Local::<v8::Name>::try_from(pri1) {
      assert_eq!(hash, name.get_identity_hash().get() as u32);
      name_count += 1;
    }
    if !hashes.insert(hash) {
      collision_count += 1;
    }
    let map =
      once((v8::Global::new(scope, pri1), i)).collect::<HashMap<_, _>>();
    // Looked up by an equal `Global`: `Global<T>` no longer borrows as
    // `&T`, so the key type is the only way in.
    assert_eq!(map[&v8::Global::new(scope, pri2)], i);
  }

  assert_eq!(name_count, 3);
  assert!(collision_count <= 2);

  for _ in 0..1 {
    let objects: v8::Local::<v8::Array> = eval(
      scope,
      r#"[
        [1, 2, 3],
        (function() { return arguments; })(1, 2, 3),
        { a: 1, b: 2, c: 3 },
        Object.create(null),
        new Map([[null, 1], ["2", 3n]]),
        new Set(),
        function f() {},
        function* f() {},
        async function f() {},
        async function* f() {},
        foo => foo,
        async bar => bar,
        class Custom extends Object { method(p) { return -p; } },
        new class MyString extends String { constructor() { super("yeaeaeah"); } },
        (() => { try { not_defined } catch(e) { return e; } })()
      ]"#)
    .unwrap()
    .try_into()
    .unwrap();

    let len = objects.length();
    assert!(len > 10);

    for i in 0..len {
      let val = objects.get_index(scope, i).unwrap();
      let hash = val.get_hash();
      let obj = v8::Local::<v8::Object>::try_from(val).unwrap();
      assert_eq!(hash, obj.get_identity_hash().get() as u32);
      if !hashes.insert(hash) {
        collision_count += 1;
      }
      let map =
        once((v8::Global::new(scope, obj), i)).collect::<HashMap<_, _>>();
      assert_eq!(map[&v8::Global::new(scope, obj)], i);
    }

    assert!(collision_count <= 2);
  }

  // TODO: add tests for `External` and for types that are not derived from
  // `v8::Value`, like `Module`, `Function/ObjectTemplate` etc.
}

#[test]
fn array_buffer_view() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = v8::String::new(
      scope,
      "new Uint8Array(new Uint8Array([22,22,23,23,23,23]).buffer, 2, 4)",
    )
    .unwrap();
    let script = v8::Script::compile(scope, source, None).unwrap();
    source.to_rust_string_lossy(scope);
    let result: v8::Local<v8::ArrayBufferView> =
      script.run(scope).unwrap().try_into().unwrap();
    assert_eq!(result.byte_length(), 4);
    assert_eq!(result.byte_offset(), 2);
    let mut dest = [0; 4];
    let copy_bytes = result.copy_contents(&mut dest);
    assert_eq!(copy_bytes, 4);
    assert_eq!(dest, [23, 23, 23, 23]);
    let slice = unsafe {
      std::slice::from_raw_parts(
        result.data() as *const u8,
        result.byte_length(),
      )
    };
    assert_eq!(dest, slice);
    let maybe_ab = result.buffer(scope);
    assert!(maybe_ab.is_some());
    let ab = maybe_ab.unwrap();
    assert_eq!(ab.byte_length(), 6);
    assert_eq!(
      result.get_backing_store().unwrap().data(),
      ab.get_backing_store().data()
    );
  }
}

#[test]
fn continuation_preserved_embedder_data() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let data = scope.get_continuation_preserved_embedder_data();
    assert!(data.is_undefined());

    let value = v8::String::new(scope, "hello").unwrap();
    scope.set_continuation_preserved_embedder_data(value.into());
    let data = scope.get_continuation_preserved_embedder_data();
    assert!(data.is_string());
    assert_eq!(data.to_rust_string_lossy(scope), "hello");

    eval(scope, "b = 2 + 3").unwrap();
    let data = scope.get_continuation_preserved_embedder_data();
    assert!(data.is_string());
    assert_eq!(data.to_rust_string_lossy(scope), "hello");
  }
}

#[test]
fn snapshot_creator() {
  let _setup_guard = setup::sequential_test();
  // First we create the snapshot, there is a single global variable 'a' set to
  // the value 3.
  let isolate_data_index;
  let context_data_index;
  let context_data_index_2;
  let startup_data = {
    let mut snapshot_creator = v8::Isolate::snapshot_creator(None, None);
    {
      v8::scope!(let scope, &mut snapshot_creator);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      eval(scope, "b = 2 + 3").unwrap();
      scope.set_default_context(context);
    }

    snapshot_creator
      .create_blob(v8::FunctionCodeHandling::Clear)
      .unwrap()
  };

  let startup_data = {
    let mut snapshot_creator =
      v8::Isolate::snapshot_creator_from_existing_snapshot(
        startup_data,
        None,
        None,
      );
    {
      // Check that the SnapshotCreator isolate has been set up correctly.
      let _ = snapshot_creator.thread_safe_handle();

      v8::scope!(let scope, &mut snapshot_creator);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      eval(scope, "a = 1 + 2").unwrap();

      scope.set_default_context(context);

      let n1 = v8::Number::new(scope, 1.0);
      let n2 = v8::Number::new(scope, 2.0);
      let n3 = v8::Number::new(scope, 3.0);
      isolate_data_index = scope.add_isolate_data(n1);
      context_data_index = scope.add_context_data(context, n2);
      context_data_index_2 = scope.add_context_data(context, n3);
    }
    snapshot_creator
      .create_blob(v8::FunctionCodeHandling::Clear)
      .unwrap()
  };
  assert!(!startup_data.is_empty());
  // Now we try to load up the snapshot and check that 'a' has the correct
  // value.
  {
    let params = v8::Isolate::create_params().snapshot_blob(startup_data);
    let isolate = &mut v8::Isolate::new(params);
    {
      v8::scope!(let scope, isolate);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      let result = eval(scope, "a === 3").unwrap();
      let true_val = v8::Boolean::new(scope, true).into();
      assert!(result.same_value(true_val));

      let result = eval(scope, "b === 5").unwrap();
      let true_val = v8::Boolean::new(scope, true).into();
      assert!(result.same_value(true_val));

      let isolate_data = scope
        .get_isolate_data_from_snapshot_once::<v8::Value>(isolate_data_index);
      assert!(isolate_data.unwrap() == v8::Number::new(scope, 1.0));
      let no_data_err = scope
        .get_isolate_data_from_snapshot_once::<v8::Value>(isolate_data_index);
      assert!(matches!(no_data_err, Err(v8::DataError::NoData { .. })));

      let context_data = scope
        .get_context_data_from_snapshot_once::<v8::Value>(context_data_index);
      assert!(context_data.unwrap() == v8::Number::new(scope, 2.0));
      let no_data_err = scope
        .get_context_data_from_snapshot_once::<v8::Value>(context_data_index);
      assert!(matches!(no_data_err, Err(v8::DataError::NoData { .. })));

      let bad_type_err = scope
        .get_context_data_from_snapshot_once::<v8::Private>(
          context_data_index_2,
        );
      assert!(matches!(bad_type_err, Err(v8::DataError::BadType { .. })));
      // Ensure we can compile a request for v8::Data
      _ = scope
        .get_context_data_from_snapshot_once::<v8::Data>(context_data_index_2);
    }
  }
}

#[test]
fn snapshot_creator_multiple_contexts() {
  let _setup_guard = setup::sequential_test();
  let startup_data = {
    let mut snapshot_creator = v8::Isolate::snapshot_creator(None, None);
    {
      let scope = pin!(v8::HandleScope::new(&mut snapshot_creator));
      let mut scope = scope.init();
      let context = v8::Context::new(&scope, Default::default());
      let scope = &mut v8::ContextScope::new(&mut scope, context);
      eval(scope, "globalThis.__bootstrap = { defaultContextProp: 1};")
        .unwrap();
      {
        let value =
          eval(scope, "globalThis.__bootstrap.defaultContextProp").unwrap();
        let one_val = v8::Number::new(scope, 1.0).into();
        assert!(value.same_value(one_val));
      }
      scope.set_default_context(context);
    }
    {
      v8::scope!(let scope, &mut snapshot_creator);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      eval(scope, "globalThis.__bootstrap = { context0Prop: 2 };").unwrap();
      {
        let value = eval(scope, "globalThis.__bootstrap.context0Prop").unwrap();
        let two_val = v8::Number::new(scope, 2.0).into();
        assert!(value.same_value(two_val));
      }
      assert_eq!(0, scope.add_context(context));
    }

    snapshot_creator
      .create_blob(v8::FunctionCodeHandling::Clear)
      .unwrap()
  };

  let startup_data = {
    let mut snapshot_creator =
      v8::Isolate::snapshot_creator_from_existing_snapshot(
        startup_data,
        None,
        None,
      );
    {
      v8::scope!(let scope, &mut snapshot_creator);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      {
        let value =
          eval(scope, "globalThis.__bootstrap.defaultContextProp").unwrap();
        let one_val = v8::Number::new(scope, 1.0).into();
        assert!(value.same_value(one_val));
      }
      {
        let value = eval(scope, "globalThis.__bootstrap.context0Prop").unwrap();
        assert!(value.is_undefined());
      }
      {
        eval(scope, "globalThis.__bootstrap.defaultContextProp2 = 3;").unwrap();
        let value =
          eval(scope, "globalThis.__bootstrap.defaultContextProp2").unwrap();
        let three_val = v8::Number::new(scope, 3.0).into();
        assert!(value.same_value(three_val));
      }
      scope.set_default_context(context);
    }
    {
      v8::scope!(let scope, &mut snapshot_creator);

      let context =
        v8::Context::from_snapshot(scope, 0, Default::default()).unwrap();
      let scope = &mut v8::ContextScope::new(scope, context);
      {
        let value =
          eval(scope, "globalThis.__bootstrap.defaultContextProp").unwrap();
        assert!(value.is_undefined());
      }
      {
        let value = eval(scope, "globalThis.__bootstrap.context0Prop").unwrap();
        let two_val = v8::Number::new(scope, 2.0).into();
        assert!(value.same_value(two_val));
      }
      {
        eval(scope, "globalThis.__bootstrap.context0Prop2 = 4;").unwrap();
        let value =
          eval(scope, "globalThis.__bootstrap.context0Prop2").unwrap();
        let four_val = v8::Number::new(scope, 4.0).into();
        assert!(value.same_value(four_val));
      }
      assert_eq!(scope.add_context(context), 0);
    }
    snapshot_creator
      .create_blob(v8::FunctionCodeHandling::Clear)
      .unwrap()
  };
  {
    let params = v8::Isolate::create_params().snapshot_blob(startup_data);
    let isolate = &mut v8::Isolate::new(params);
    {
      v8::scope!(let scope, isolate);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      {
        let value = eval(scope, "globalThis.__bootstrap.context0Prop").unwrap();
        assert!(value.is_undefined());
      }
      {
        let value =
          eval(scope, "globalThis.__bootstrap.context0Prop2").unwrap();
        assert!(value.is_undefined());
      }
      {
        let value =
          eval(scope, "globalThis.__bootstrap.defaultContextProp").unwrap();
        let one_val = v8::Number::new(scope, 1.0).into();
        assert!(value.same_value(one_val));
      }
      {
        let value =
          eval(scope, "globalThis.__bootstrap.defaultContextProp2").unwrap();
        let three_val = v8::Number::new(scope, 3.0).into();
        assert!(value.same_value(three_val));
      }
    }
    {
      v8::scope!(let scope, isolate);

      let context =
        v8::Context::from_snapshot(scope, 0, Default::default()).unwrap();
      let scope = &mut v8::ContextScope::new(scope, context);
      {
        let value =
          eval(scope, "globalThis.__bootstrap.defaultContextProp").unwrap();
        assert!(value.is_undefined());
      }
      {
        let value =
          eval(scope, "globalThis.__bootstrap.defaultContextProp2").unwrap();
        assert!(value.is_undefined());
      }
      {
        let value = eval(scope, "globalThis.__bootstrap.context0Prop").unwrap();
        let two_val = v8::Number::new(scope, 2.0).into();
        assert!(value.same_value(two_val));
      }
      {
        let value =
          eval(scope, "globalThis.__bootstrap.context0Prop2").unwrap();
        let four_val = v8::Number::new(scope, 4.0).into();
        assert!(value.same_value(four_val));
      }
    }
  }
}

#[test]
fn snapshot_creator_context_embedder_data() {
  let _setup_guard = setup::sequential_test();
  let startup_data = {
    let mut snapshot_creator = v8::Isolate::snapshot_creator(None, None);
    {
      let scope = pin!(v8::HandleScope::new(&mut snapshot_creator));
      let mut scope = scope.init();
      let context = v8::Context::new(&scope, Default::default());
      let scope = &mut v8::ContextScope::new(&mut scope, context);
      let x = eval(scope, "({ prop: 1 })").unwrap();
      context.set_embedder_data(0, x);
      {
        let value = context.get_embedder_data(scope, 0).unwrap();
        let key = v8::String::new(scope, "prop").unwrap();
        let prop = value.cast::<v8::Object>().get(scope, key.into()).unwrap();
        let one_val = v8::Number::new(scope, 1.0).into();
        assert!(prop.same_value(one_val));
      }
      context.clear_all_slots();
      scope.set_default_context(context);
    }

    snapshot_creator
      .create_blob(v8::FunctionCodeHandling::Clear)
      .unwrap()
  };

  let startup_data = {
    let mut snapshot_creator =
      v8::Isolate::snapshot_creator_from_existing_snapshot(
        startup_data,
        None,
        None,
      );
    {
      v8::scope!(let scope, &mut snapshot_creator);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      {
        let value = context.get_embedder_data(scope, 0).unwrap();
        let key = v8::String::new(scope, "prop").unwrap();
        let prop = value.cast::<v8::Object>().get(scope, key.into()).unwrap();
        let one_val = v8::Number::new(scope, 1.0).into();
        assert!(prop.same_value(one_val));
      }
      {
        let x = v8::String::new(scope, "prop2").unwrap().into();
        context.set_embedder_data(2, x);
        let value = context.get_embedder_data(scope, 2).unwrap();
        assert!(value.same_value(x));
      }
      context.clear_all_slots();
      scope.set_default_context(context);
    }
    snapshot_creator
      .create_blob(v8::FunctionCodeHandling::Clear)
      .unwrap()
  };
  {
    let params = v8::Isolate::create_params().snapshot_blob(startup_data);
    let isolate = &mut v8::Isolate::new(params);
    {
      v8::scope!(let scope, isolate);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      {
        let value = context.get_embedder_data(scope, 0).unwrap();
        let key = v8::String::new(scope, "prop").unwrap();
        let prop = value.cast::<v8::Object>().get(scope, key.into()).unwrap();
        let one_val = v8::Number::new(scope, 1.0).into();
        assert!(prop.same_value(one_val));
      }
      {
        let x = v8::String::new(scope, "prop2").unwrap().into();
        let value = context.get_embedder_data(scope, 2).unwrap();
        assert!(value.same_value(x));
      }
    }
  }
}

#[test]
fn external_references() {
  let _setup_guard = setup::sequential_test();
  // Allocate externals for the test.
  let external_ptr =
    Box::into_raw(vec![0_u8, 1, 2, 3, 4].into_boxed_slice()) as *mut c_void;
  // Push them to the external reference table.
  let refs = [
    v8::ExternalReference {
      function: fn_callback.map_fn_to(),
    },
    v8::ExternalReference {
      function: fn_callback_external.map_fn_to(),
    },
    v8::ExternalReference {
      pointer: external_ptr,
    },
    v8::ExternalReference {
      pointer: std::ptr::null_mut(),
    },
  ];
  // Exercise the Debug impl
  println!("{refs:?}");
  // First we create the snapshot, there is a single global variable 'a' set to
  // the value 3.
  let startup_data = {
    let mut snapshot_creator =
      v8::Isolate::snapshot_creator(Some(refs.to_vec().into()), None);
    {
      v8::scope!(let scope, &mut snapshot_creator);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);

      // create function using template
      let external = v8::External::new(scope, external_ptr);
      let fn_template = v8::FunctionTemplate::builder(fn_callback_external)
        .data(external.into())
        .build(scope);
      let function = fn_template
        .get_function(scope)
        .expect("Unable to create function");

      let global = context.global(scope);
      let key = v8::String::new(scope, "F").unwrap();
      global.set(scope, key.into(), function.into());

      scope.set_default_context(context);
    }
    snapshot_creator
      .create_blob(v8::FunctionCodeHandling::Clear)
      .unwrap()
  };
  assert!(!startup_data.is_empty());
  // Now we try to load up the snapshot and check that 'a' has the correct
  // value.
  {
    let params = v8::Isolate::create_params()
      .snapshot_blob(startup_data)
      .external_references(refs.to_vec().into());
    let isolate = &mut v8::Isolate::new(params);
    {
      v8::scope!(let scope, isolate);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);

      let result = eval(scope, "if(F() != 'wrong answer') throw 'boom1'");
      assert!(result.is_none());

      let result = eval(scope, "if(F() != 'Hello callback!') throw 'boom2'");
      assert!(result.is_some());
    }
  }
}

#[test]
fn uint8_array() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source =
      v8::String::new(scope, "new Uint8Array([23,23,23,23])").unwrap();
    let script = v8::Script::compile(scope, source, None).unwrap();
    source.to_rust_string_lossy(scope);
    let result: v8::Local<v8::ArrayBufferView> =
      script.run(scope).unwrap().try_into().unwrap();
    assert_eq!(result.byte_length(), 4);
    assert_eq!(result.byte_offset(), 0);
    let mut dest = [0; 4];
    let copy_bytes = result.copy_contents(&mut dest);
    assert_eq!(copy_bytes, 4);
    assert_eq!(dest, [23, 23, 23, 23]);
    let maybe_ab = result.buffer(scope);
    assert!(maybe_ab.is_some());
    let ab = maybe_ab.unwrap();
    let uint8_array = v8::Uint8Array::new(scope, ab, 0, 0);
    assert!(uint8_array.is_some());
  }
}

#[test]
// Note: previous versions of this test checked MAX_LENGTH as well however with sandbox,
// this does not seem to be well defined anymore.
fn typed_array_constructors() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let ab = v8::ArrayBuffer::new(scope, 8);

  let t = v8::Uint8Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_uint8_array());
  assert_eq!(t.length(), 0);

  let t = v8::Uint8ClampedArray::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_uint8_clamped_array());
  assert_eq!(t.length(), 0);

  let t = v8::Int8Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_int8_array());
  assert_eq!(t.length(), 0);

  let t = v8::Uint16Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_uint16_array());
  assert_eq!(t.length(), 0);

  let t = v8::Int16Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_int16_array());
  assert_eq!(t.length(), 0);

  let t = v8::Uint32Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_uint32_array());
  assert_eq!(t.length(), 0);

  let t = v8::Int32Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_int32_array());
  assert_eq!(t.length(), 0);

  let t = v8::Float16Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_float16_array());
  assert_eq!(t.length(), 0);

  let t = v8::Float32Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_float32_array());
  assert_eq!(t.length(), 0);

  let t = v8::Float64Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_float64_array());
  assert_eq!(t.length(), 0);

  let t = v8::BigUint64Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_big_uint64_array());
  assert_eq!(t.length(), 0);

  let t = v8::BigInt64Array::new(scope, ab, 0, 0).unwrap();
  assert!(t.is_big_int64_array());
  assert_eq!(t.length(), 0);

  // v8::ArrayBuffer::new raises a fatal if the length is > kMaxLength, so we test this behavior
  // through the JS side of things, where a non-fatal RangeError is thrown in such cases.
  {
    v8::tc_scope!(let scope, scope);

    eval(
      scope,
      &format!("new Uint8Array({})", v8::Uint8Array::MAX_LENGTH + 1),
    );
    // Array is too big (> max_length) - expecting this threw a RangeError
    assert!(scope.has_caught());
  }
}

#[test]
fn dynamic_import() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

  fn dynamic_import_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _host_defined_options: v8::Local<'s, v8::Data>,
    _resource_name: v8::Local<'s, v8::Value>,
    specifier: v8::Local<'s, v8::String>,
    _import_attributes: v8::Local<'s, v8::FixedArray>,
  ) -> Option<v8::Local<'s, v8::Promise>> {
    assert!(
      specifier.strict_equals(v8::String::new(scope, "bar.js").unwrap().into())
    );
    let e = v8::String::new(scope, "boom").unwrap();
    scope.throw_exception(e.into());
    CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    None
  }
  isolate.set_host_import_module_dynamically_callback(dynamic_import_cb);

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let result = eval(
      scope,
      "(async function () {\n\
         let x = await import('bar.js');\n\
       })();",
    );
    assert!(result.is_some());
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
  }
}

#[test]
#[cfg(not(feature = "v8_enable_sandbox"))]
fn shared_array_buffer() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let sab = v8::SharedArrayBuffer::new(scope, 16).unwrap();
    let shared_bs_1 = sab.get_backing_store();
    shared_bs_1[5].set(12);
    shared_bs_1[12].set(52);

    let global = context.global(scope);
    let key = v8::String::new(scope, "shared").unwrap();
    let r = global
      .create_data_property(scope, key.into(), sab.into())
      .unwrap();
    assert!(r);
    let source = v8::String::new(
      scope,
      r"sharedBytes = new Uint8Array(shared);
        sharedBytes[2] = 16;
        sharedBytes[14] = 62;
        sharedBytes[5] + sharedBytes[12]",
    )
    .unwrap();
    let script = v8::Script::compile(scope, source, None).unwrap();

    let result: v8::Local<v8::Integer> =
      script.run(scope).unwrap().try_into().unwrap();
    assert_eq!(result.value(), 64);
    assert_eq!(shared_bs_1[2].get(), 16);
    assert_eq!(shared_bs_1[14].get(), 62);

    let data: Box<[u8]> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9].into_boxed_slice();
    let bs = v8::SharedArrayBuffer::new_backing_store_from_boxed_slice(data);
    assert_eq!(bs.byte_length(), 10);
    assert!(bs.is_shared());

    let shared_bs_2 = bs.make_shared();
    assert_eq!(shared_bs_2.byte_length(), 10);
    assert!(shared_bs_2.is_shared());

    let ab = v8::SharedArrayBuffer::with_backing_store(scope, &shared_bs_2);
    let shared_bs_3 = ab.get_backing_store();
    assert_eq!(shared_bs_3.byte_length(), 10);
    assert_eq!(shared_bs_3[0].get(), 0);
    assert_eq!(shared_bs_3[9].get(), 9);

    // Empty
    let ab = v8::SharedArrayBuffer::new(scope, 0).unwrap();
    assert_eq!(ab.byte_length(), 0);
    assert!(ab.get_backing_store().is_shared());
  }
}

#[test]
fn typeof_checker() {
  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let value_1 = eval(scope, "").unwrap();
  let type_of = value_1.type_of(scope);
  let value_2 = eval(scope, "").unwrap();
  let type_of_2 = value_2.type_of(scope);
  assert_eq!(type_of, type_of_2);
  let value_3 = eval(scope, "1").unwrap();
  let type_of_3 = value_3.type_of(scope);
  assert_ne!(type_of_2, type_of_3);
}

#[test]
#[allow(clippy::cognitive_complexity)]
#[allow(clippy::eq_op)]
fn value_checker() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let value = eval(scope, "undefined").unwrap();
    assert!(value.is_undefined());
    assert!(value.is_null_or_undefined());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Primitive>::try_from(value).unwrap());
    assert!(value == v8::undefined(scope));
    assert!(value != v8::null(scope));
    assert!(value != v8::Boolean::new(scope, false));
    assert!(value != v8::Integer::new(scope, 0));

    let value = eval(scope, "null").unwrap();
    assert!(value.is_null());
    assert!(value.is_null_or_undefined());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Primitive>::try_from(value).unwrap());
    assert!(value == v8::null(scope));
    assert!(value == v8::Global::new(scope, value));
    assert!(v8::Global::new(scope, value) == v8::Global::new(scope, value));
    assert!(v8::Global::new(scope, value) == v8::null(scope));
    assert!(value != v8::undefined(scope));
    assert!(value != v8::Boolean::new(scope, false));
    assert!(value != v8::Integer::new(scope, 0));
    assert!(value.to_boolean(scope) == v8::Boolean::new(scope, false));
    assert!(!value.boolean_value(scope));

    let value = eval(scope, "true").unwrap();
    assert!(value.is_boolean());
    assert!(value.is_true());
    assert!(!value.is_false());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Boolean>::try_from(value).unwrap());
    assert!(value == v8::Boolean::new(scope, true));
    assert!(value == v8::Global::new(scope, value));
    assert!(v8::Global::new(scope, value) == v8::Global::new(scope, value));
    assert!(v8::Global::new(scope, value) == eval(scope, "!false").unwrap());
    assert!(v8::Global::new(scope, value) != eval(scope, "1").unwrap());
    assert!(value != v8::Boolean::new(scope, false));
    assert!(value.boolean_value(scope));

    let value = eval(scope, "false").unwrap();
    assert!(value.is_boolean());
    assert!(!value.is_true());
    assert!(value.is_false());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Boolean>::try_from(value).unwrap());
    assert!(value == v8::Boolean::new(scope, false));
    assert!(value == v8::Global::new(scope, value));
    assert!(v8::Global::new(scope, value) == v8::Global::new(scope, value));
    assert!(v8::Global::new(scope, value) == eval(scope, "!true").unwrap());
    assert!(v8::Global::new(scope, value) != eval(scope, "0").unwrap());
    assert!(value != v8::Boolean::new(scope, true));
    assert!(value != v8::null(scope));
    assert!(value != v8::undefined(scope));
    assert!(value != v8::Integer::new(scope, 0));
    assert!(!value.boolean_value(scope));

    let value = eval(scope, "'name'").unwrap();
    assert!(value.is_name());
    assert!(value.is_string());
    assert!(value == value);
    assert!(value == v8::Local::<v8::String>::try_from(value).unwrap());
    assert!(value == v8::String::new(scope, "name").unwrap());
    assert!(value != v8::String::new(scope, "name\0").unwrap());
    assert!(value != v8::Object::new(scope));
    assert!(value.to_boolean(scope) == v8::Boolean::new(scope, true));
    assert!(value.boolean_value(scope));

    let value = eval(scope, "Symbol()").unwrap();
    assert!(value.is_name());
    assert!(value.is_symbol());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Symbol>::try_from(value).unwrap());
    assert!(value == v8::Global::new(scope, value));
    assert!(v8::Global::new(scope, value) == v8::Global::new(scope, value));
    assert!(value != eval(scope, "Symbol()").unwrap());
    assert!(v8::Global::new(scope, value) != eval(scope, "Symbol()").unwrap());

    let value = eval(scope, "() => 0").unwrap();
    assert!(value.is_function());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Function>::try_from(value).unwrap());
    assert!(value == v8::Global::new(scope, value));
    assert!(v8::Global::new(scope, value) == v8::Global::new(scope, value));
    assert!(value != eval(scope, "() => 0").unwrap());
    assert!(v8::Global::new(scope, value) != eval(scope, "() => 0").unwrap());

    let value = eval(scope, "async () => 0").unwrap();
    assert!(value.is_async_function());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Function>::try_from(value).unwrap());
    assert!(v8::Global::new(scope, value) == v8::Global::new(scope, value));
    assert!(value != v8::Object::new(scope));
    assert!(v8::Global::new(scope, value) != v8::Object::new(scope));

    let value = eval(scope, "[]").unwrap();
    assert!(value.is_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Array>::try_from(value).unwrap());
    assert!(value != v8::Array::new(scope, 0));

    let value = eval(scope, "9007199254740995n").unwrap();
    assert!(value.is_big_int());
    assert!(value.to_big_int(scope).is_some());
    assert!(value == value);
    assert!(value == v8::Local::<v8::BigInt>::try_from(value).unwrap());
    assert!(value == eval(scope, "1801439850948199n * 5n").unwrap());
    assert!(value != eval(scope, "1801439850948199 * 5").unwrap());
    let detail_string = value.to_detail_string(scope).unwrap();
    let detail_string = detail_string.to_rust_string_lossy(scope);
    assert_eq!("9007199254740995", detail_string);

    let value = eval(scope, "123").unwrap();
    assert!(value.is_number());
    assert!(value.is_int32());
    assert!(value.is_uint32());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Number>::try_from(value).unwrap());
    assert!(value == v8::Integer::new(scope, 123));
    assert!(value == v8::Number::new(scope, 123f64));
    assert!(value == value.to_int32(scope).unwrap());
    assert!(value != value.to_string(scope).unwrap());
    assert_eq!(123, value.to_uint32(scope).unwrap().value());
    assert_eq!(123, value.to_int32(scope).unwrap().value());
    assert_eq!(123, value.to_integer(scope).unwrap().value());
    assert_eq!(123, value.integer_value(scope).unwrap());
    assert_eq!(123, value.uint32_value(scope).unwrap());
    assert_eq!(123, value.int32_value(scope).unwrap());

    let value = eval(scope, "12.3").unwrap();
    assert!(value.is_number());
    assert!(!value.is_int32());
    assert!(!value.is_uint32());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Number>::try_from(value).unwrap());
    assert!(value == v8::Number::new(scope, 12.3f64));
    assert!(value != value.to_integer(scope).unwrap());
    assert!(12.3 - value.number_value(scope).unwrap() < 0.00001);

    let value = eval(scope, "-123").unwrap();
    assert!(value.is_number());
    assert!(value.is_int32());
    assert!(!value.is_uint32());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Int32>::try_from(value).unwrap());
    assert!(value == v8::Integer::new(scope, -123));
    assert!(value == v8::Number::new(scope, -123f64));
    assert!(value != v8::String::new(scope, "-123").unwrap());
    assert!(
      value
        == v8::Integer::new_from_unsigned(scope, -123i32 as u32)
          .to_int32(scope)
          .unwrap()
    );
    // The following test does not pass. This appears to be a V8 bug.
    // assert!(value != value.to_uint32(scope).unwrap());

    let value = eval(scope, "NaN").unwrap();
    assert!(value.is_number());
    assert!(!value.is_int32());
    assert!(!value.is_uint32());
    assert!(!value.strict_equals(value));
    assert!(
      value.to_string(scope).unwrap() == v8::String::new(scope, "NaN").unwrap()
    );

    let value = eval(scope, "({})").unwrap();
    assert!(value.is_object());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Object>::try_from(value).unwrap());
    assert!(value == v8::Global::new(scope, value));
    assert!(v8::Global::new(scope, value) == v8::Global::new(scope, value));
    assert!(value != v8::Object::new(scope));
    assert!(v8::Global::new(scope, value) != v8::Object::new(scope));

    let value = eval(scope, "new Date()").unwrap();
    assert!(value.is_date());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Date>::try_from(value).unwrap());
    assert!(value != eval(scope, "new Date()").unwrap());

    let value = eval(scope, "(function(){return arguments})()").unwrap();
    assert!(value.is_arguments_object());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Object>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Promise(function(){})").unwrap();
    assert!(value.is_promise());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Promise>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Map()").unwrap();
    assert!(value.is_map());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Map>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Set").unwrap();
    assert!(value.is_set());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Set>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Map().entries()").unwrap();
    assert!(value.is_map_iterator());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Object>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Set().entries()").unwrap();
    assert!(value.is_set_iterator());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Object>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(
      scope,
      r#"
    function* values() {
      for (var i = 0; i < arguments.length; i++) {
        yield arguments[i];
      }
    }
    values(1, 2, 3)"#,
    )
    .unwrap();
    assert!(value.is_generator_object());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Object>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new WeakMap()").unwrap();
    assert!(value.is_weak_map());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Object>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new WeakSet()").unwrap();
    assert!(value.is_weak_set());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Object>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new ArrayBuffer(8)").unwrap();
    assert!(value.is_array_buffer());
    assert!(value == value);
    assert!(value == v8::Local::<v8::ArrayBuffer>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Uint8Array([])").unwrap();
    assert!(value.is_uint8_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Uint8Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Uint8ClampedArray([])").unwrap();
    assert!(value.is_uint8_clamped_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(
      value == v8::Local::<v8::Uint8ClampedArray>::try_from(value).unwrap()
    );
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Int8Array([])").unwrap();
    assert!(value.is_int8_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Int8Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Uint16Array([])").unwrap();
    assert!(value.is_uint16_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Uint16Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Int16Array([])").unwrap();
    assert!(value.is_int16_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Int16Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Uint32Array([])").unwrap();
    assert!(value.is_uint32_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Uint32Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Int32Array([])").unwrap();
    assert!(value.is_int32_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Int32Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Float32Array([])").unwrap();
    assert!(value.is_float32_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Float32Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Float64Array([])").unwrap();
    assert!(value.is_float64_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Float64Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new BigInt64Array([])").unwrap();
    assert!(value.is_big_int64_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::BigInt64Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new BigUint64Array([])").unwrap();
    assert!(value.is_big_uint64_array());
    assert!(value.is_array_buffer_view());
    assert!(value.is_typed_array());
    assert!(value == value);
    assert!(value == v8::Local::<v8::BigUint64Array>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new SharedArrayBuffer(64)").unwrap();
    assert!(value.is_shared_array_buffer());
    assert!(value == value);
    assert!(
      value == v8::Local::<v8::SharedArrayBuffer>::try_from(value).unwrap()
    );
    assert!(value != v8::Object::new(scope));

    let value = eval(scope, "new Proxy({},{})").unwrap();
    assert!(value.is_proxy());
    assert!(value == value);
    assert!(value == v8::Local::<v8::Proxy>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));

    // Other checker, Just check if it can be called
    value.is_external();
    value.is_module_namespace_object();
    value.is_wasm_module_object();
  }
}

#[test]
fn try_from_data() {
  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let mut module_source = mock_source(scope, "answer.js", "fail()");
  let function_callback =
    |_: &mut v8::PinScope,
     _: v8::FunctionCallbackArguments,
     _: v8::ReturnValue<v8::Value>| { unreachable!() };

  let function_template = v8::FunctionTemplate::new(scope, function_callback);
  let d: v8::Local<v8::Data> = function_template.into();
  assert!(d.is_function_template());
  assert!(!d.is_module());
  assert!(!d.is_object_template());
  assert!(!d.is_private());
  assert!(!d.is_value());
  assert!(
    v8::Local::<v8::FunctionTemplate>::try_from(d).unwrap()
      == function_template
  );

  let module =
    v8::script_compiler::compile_module(scope, &mut module_source).unwrap();
  let d: v8::Local<v8::Data> = module.into();
  assert!(!d.is_function_template());
  assert!(d.is_module());
  assert!(!d.is_object_template());
  assert!(!d.is_private());
  assert!(!d.is_value());
  assert!(v8::Local::<v8::Module>::try_from(d).unwrap() == module);

  let object_template = v8::ObjectTemplate::new(scope);
  let d: v8::Local<v8::Data> = object_template.into();
  assert!(!d.is_function_template());
  assert!(!d.is_module());
  assert!(d.is_object_template());
  assert!(!d.is_private());
  assert!(!d.is_value());
  assert!(
    v8::Local::<v8::ObjectTemplate>::try_from(d).unwrap() == object_template
  );

  let p: v8::Local<v8::Data> = v8::Private::new(scope, None).into();
  assert!(!p.is_function_template());
  assert!(!p.is_module());
  assert!(!p.is_object_template());
  assert!(p.is_private());
  assert!(!p.is_value());

  let values: &[v8::Local<v8::Value>] = &[
    v8::null(scope).into(),
    v8::undefined(scope).into(),
    v8::BigInt::new_from_u64(scope, 1337).into(),
    v8::Boolean::new(scope, true).into(),
    v8::Function::new(scope, function_callback).unwrap().into(),
    v8::Number::new(scope, 42.0).into(),
    v8::Object::new(scope).into(),
    v8::Symbol::new(scope, None).into(),
    v8::String::new(scope, "hello").unwrap().into(),
  ];
  for &v in values {
    let d: v8::Local<v8::Data> = v.into();
    assert!(!d.is_function_template());
    assert!(!d.is_module());
    assert!(!d.is_object_template());
    assert!(!d.is_private());
    assert!(d.is_value());
    assert!(v8::Local::<v8::Value>::try_from(d).unwrap() == v);
  }
}

#[test]
fn try_from_value() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    {
      let value: v8::Local<v8::Value> = v8::undefined(scope).into();
      let _primitive = v8::Local::<v8::Primitive>::try_from(value).unwrap();
      assert!(matches!(
        v8::Local::<v8::Object>::try_from(value),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::Object>()
      ));
      assert!(matches!(
        v8::Local::<v8::Int32>::try_from(value),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::Int32>()
      ));
    }

    {
      let value: v8::Local<v8::Value> = v8::Boolean::new(scope, true).into();
      let primitive = v8::Local::<v8::Primitive>::try_from(value).unwrap();
      let _boolean = v8::Local::<v8::Boolean>::try_from(value).unwrap();
      let _boolean = v8::Local::<v8::Boolean>::try_from(primitive).unwrap();
      assert!(matches!(
        v8::Local::<v8::String>::try_from(value),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::String>()
      ));
      assert!(matches!(
        v8::Local::<v8::Number>::try_from(primitive),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::Number>()
      ));
    }

    {
      let value: v8::Local<v8::Value> = v8::Number::new(scope, -1234f64).into();
      let primitive = v8::Local::<v8::Primitive>::try_from(value).unwrap();
      let _number = v8::Local::<v8::Number>::try_from(value).unwrap();
      let number = v8::Local::<v8::Number>::try_from(primitive).unwrap();
      let _integer = v8::Local::<v8::Integer>::try_from(value).unwrap();
      let _integer = v8::Local::<v8::Integer>::try_from(primitive).unwrap();
      let integer = v8::Local::<v8::Integer>::try_from(number).unwrap();
      let _int32 = v8::Local::<v8::Int32>::try_from(value).unwrap();
      let _int32 = v8::Local::<v8::Int32>::try_from(primitive).unwrap();
      let _int32 = v8::Local::<v8::Int32>::try_from(integer).unwrap();
      let _int32 = v8::Local::<v8::Int32>::try_from(number).unwrap();
      assert!(matches!(
        v8::Local::<v8::String>::try_from(value),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::String>()
      ));
      assert!(matches!(
        v8::Local::<v8::Boolean>::try_from(primitive),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::Boolean>()
      ));
      assert!(matches!(
        v8::Local::<v8::Uint32>::try_from(integer),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::Uint32>()
      ));
    }

    {
      let value: v8::Local<v8::Value> = eval(scope, "(() => {})").unwrap();
      let object = v8::Local::<v8::Object>::try_from(value).unwrap();
      let _function = v8::Local::<v8::Function>::try_from(value).unwrap();
      let _function = v8::Local::<v8::Function>::try_from(object).unwrap();
      assert!(matches!(
        v8::Local::<v8::Primitive>::try_from(value),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::Primitive>()
      ));
      assert!(matches!(
        v8::Local::<v8::BigInt>::try_from(value),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::BigInt>()
      ));
      assert!(matches!(
        v8::Local::<v8::NumberObject>::try_from(value),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::NumberObject>()
      ));
      assert!(matches!(
        v8::Local::<v8::NumberObject>::try_from(object),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::NumberObject>()
      ));
      assert!(matches!(
        v8::Local::<v8::Set>::try_from(value),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::Set>()
      ));
      assert!(matches!(
        v8::Local::<v8::Set>::try_from(object),
        Err(v8::DataError::BadType { expected, .. })
          if expected == type_name::<v8::Set>()
      ));
    }
  }
}

struct ClientCounterState {
  count_run_message_loop_on_pause: usize,
  count_quit_message_loop_on_pause: usize,
  count_run_if_waiting_for_debugger: usize,
  count_generate_unique_id: i64,
}

impl ClientCounterState {
  fn new() -> Self {
    Self {
      count_run_message_loop_on_pause: 0,
      count_quit_message_loop_on_pause: 0,
      count_run_if_waiting_for_debugger: 0,
      count_generate_unique_id: 0,
    }
  }
}
#[derive(Clone)]
struct ClientCounter {
  state: Rc<RefCell<ClientCounterState>>,
}

impl ClientCounter {
  fn new() -> Self {
    Self {
      state: Rc::new(RefCell::new(ClientCounterState::new())),
    }
  }
}

impl v8::inspector::V8InspectorClientImpl for ClientCounter {
  fn run_message_loop_on_pause(&self, context_group_id: i32) {
    assert_eq!(context_group_id, 1);
    self.state.borrow_mut().count_run_message_loop_on_pause += 1;
  }

  fn quit_message_loop_on_pause(&self) {
    self.state.borrow_mut().count_quit_message_loop_on_pause += 1;
  }

  fn run_if_waiting_for_debugger(&self, context_group_id: i32) {
    assert_eq!(context_group_id, 1);
    self.state.borrow_mut().count_run_message_loop_on_pause += 1;
  }

  fn generate_unique_id(&self) -> i64 {
    self.state.borrow_mut().count_generate_unique_id += 1;
    self.state.borrow().count_generate_unique_id
  }
}

struct ChannelCounterState {
  count_send_response: usize,
  responses: Vec<String>,
  count_send_notification: usize,
  notifications: Vec<String>,
  count_flush_protocol_notifications: usize,
}

impl ChannelCounterState {
  pub fn new() -> Self {
    Self {
      count_send_response: 0,
      responses: vec![],
      count_send_notification: 0,
      notifications: vec![],
      count_flush_protocol_notifications: 0,
    }
  }
}

#[derive(Clone)]
pub struct ChannelCounter {
  state: Rc<RefCell<ChannelCounterState>>,
}

impl ChannelCounter {
  fn new() -> Self {
    Self {
      state: Rc::new(RefCell::new(ChannelCounterState::new())),
    }
  }
}

impl v8::inspector::ChannelImpl for ChannelCounter {
  fn send_response(
    &self,
    call_id: i32,
    message: v8::UniquePtr<v8::inspector::StringBuffer>,
  ) {
    let message = message.unwrap().string().to_string();
    println!("send_response call_id {call_id} message {message}");
    let mut state = self.state.borrow_mut();
    state.count_send_response += 1;
    state.responses.push(message);
  }
  fn send_notification(
    &self,
    message: v8::UniquePtr<v8::inspector::StringBuffer>,
  ) {
    let msg = message.unwrap().string().to_string();
    println!("send_notification message {msg}");
    let mut state = self.state.borrow_mut();
    state.count_send_notification += 1;
    state.notifications.push(msg);
  }
  fn flush_protocol_notifications(&self) {
    self.state.borrow_mut().count_flush_protocol_notifications += 1;
  }
}

struct TestInspectable {
  value: v8::Global<v8::Value>,
  drop_count: Arc<AtomicUsize>,
}

impl v8::inspector::InspectableImpl for TestInspectable {
  fn get<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Context>,
  ) -> v8::Local<'s, v8::Value> {
    assert_eq!(scope.get_current_context(), context);
    v8::Local::new(scope, &self.value)
  }
}

impl Drop for TestInspectable {
  fn drop(&mut self) {
    self.drop_count.fetch_add(1, Ordering::SeqCst);
  }
}

#[test]
fn inspector_can_dispatch_method() {
  use v8::inspector::*;

  let message = String::from("Runtime.enable");
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  assert!(V8InspectorSession::can_dispatch_method(string_view));

  let message = String::from("Debugger.enable");
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  assert!(V8InspectorSession::can_dispatch_method(string_view));

  let message = String::from("Profiler.enable");
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  assert!(V8InspectorSession::can_dispatch_method(string_view));

  let message = String::from("HeapProfiler.enable");
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  assert!(V8InspectorSession::can_dispatch_method(string_view));

  let message = String::from("Console.enable");
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  assert!(V8InspectorSession::can_dispatch_method(string_view));

  let message = String::from("Schema.getDomains");
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  assert!(V8InspectorSession::can_dispatch_method(string_view));

  let message = String::from("Foo.enable");
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  assert!(!V8InspectorSession::can_dispatch_method(string_view));

  let message = String::from("Bar.enable");
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  assert!(!V8InspectorSession::can_dispatch_method(string_view));
}

#[test]
fn inspector_dispatch_protocol_message() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;
  let default_client = ClientCounter::new();
  let inspector_client =
    V8InspectorClient::new(Box::new(default_client.clone()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let mut _scope = v8::ContextScope::new(scope, context);

  let name = b"";
  let name_view = StringView::from(&name[..]);
  let aux_data = StringView::from(&name[..]);
  inspector.context_created(context, 1, name_view, aux_data);

  let counter = ChannelCounter::new();
  let state = b"{}";
  let state_view = StringView::from(&state[..]);
  let session = inspector.connect(
    1,
    Channel::new(Box::new(counter.clone())),
    state_view,
    V8InspectorClientTrustLevel::Untrusted,
  );
  let message = String::from(
    r#"{"id":1,"method":"Network.enable","params":{"maxPostDataSize":65536}}"#,
  );
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  session.dispatch_protocol_message(string_view);
  let state = counter.state.borrow();
  assert_eq!(state.count_send_response, 1);
  assert_eq!(state.count_send_notification, 0);
  assert_eq!(state.count_flush_protocol_notifications, 0);
  inspector.context_destroyed(context);
}

#[test]
fn inspector_release_object_group() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;

  let inspector_client = V8InspectorClient::new(Box::new(ClientCounter::new()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let _scope = &mut v8::ContextScope::new(scope, context);

  let name = StringView::from(&b""[..]);
  inspector.context_created(context, 1, name, name);

  let channel = ChannelCounter::new();
  let session = inspector.connect(
    1,
    Channel::new(Box::new(channel.clone())),
    StringView::from(&b"{}"[..]),
    V8InspectorClientTrustLevel::Untrusted,
  );

  session.dispatch_protocol_message(StringView::from(
    &br#"{"id":1,"method":"Runtime.evaluate","params":{"expression":"({ answer: 42 })","objectGroup":"rusty-v8-test","contextId":1}}"#[..],
  ));

  let object_id = {
    let state = channel.state.borrow();
    assert_eq!(state.responses.len(), 1);
    state.responses[0]
      .split_once(r#""objectId":""#)
      .unwrap()
      .1
      .split_once('"')
      .unwrap()
      .0
      .to_string()
  };

  session.release_object_group(StringView::from(&b"rusty-v8-test"[..]));
  let get_properties = format!(
    r#"{{"id":2,"method":"Runtime.getProperties","params":{{"objectId":"{object_id}"}}}}"#,
  );
  session
    .dispatch_protocol_message(StringView::from(get_properties.as_bytes()));

  let state = channel.state.borrow();
  assert_eq!(state.responses.len(), 2);
  assert!(state.responses[1].contains(r#""code":-32000"#));
  assert!(state.responses[1].contains("Could not find object with given id"));
}

#[test]
fn inspector_wrap_object() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;

  let inspector_client = V8InspectorClient::new(Box::new(ClientCounter::new()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let channel = ChannelCounter::new();
  let session = inspector.connect(
    1,
    Channel::new(Box::new(channel.clone())),
    StringView::from(&b"{}"[..]),
    V8InspectorClientTrustLevel::Untrusted,
  );

  let value = eval(scope, "({ answer: 42 })").unwrap();
  assert!(
    session
      .wrap_object(
        scope,
        context,
        value,
        StringView::from(&b"rusty-v8-test"[..]),
        false,
      )
      .is_none()
  );

  let name = StringView::from(&b""[..]);
  inspector.context_created(context, 1, name, name);

  let remote_object = session
    .wrap_object(
      scope,
      context,
      value,
      StringView::from(&b"rusty-v8-test"[..]),
      false,
    )
    .unwrap();
  let json = String::from_utf8(
    v8::crdtp::cbor_to_json(&remote_object.to_bytes()).unwrap(),
  )
  .unwrap();
  assert!(json.contains(r#""type":"object""#));
  assert!(!json.contains(r#""preview":"#));
  let object_id = json
    .split_once(r#""objectId":""#)
    .unwrap()
    .1
    .split_once('"')
    .unwrap()
    .0;

  let get_properties = format!(
    r#"{{"id":1,"method":"Runtime.getProperties","params":{{"objectId":"{object_id}","ownProperties":true}}}}"#,
  );
  session
    .dispatch_protocol_message(StringView::from(get_properties.as_bytes()));

  let preview_object = session
    .wrap_object(
      scope,
      context,
      value,
      StringView::from(&b"rusty-v8-test"[..]),
      true,
    )
    .unwrap();
  let preview_json = String::from_utf8(
    v8::crdtp::cbor_to_json(&preview_object.to_bytes()).unwrap(),
  )
  .unwrap();
  assert!(preview_json.contains(r#""preview":{"#));
  assert!(preview_json.contains(r#""name":"answer""#));

  {
    let state = channel.state.borrow();
    assert_eq!(state.responses.len(), 1);
    assert!(state.responses[0].contains(r#""name":"answer""#));
    assert!(state.responses[0].contains(r#""value":42"#));
  }
  inspector.context_destroyed(context);
}

#[test]
fn inspector_unwrap_object() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;

  let inspector_client = V8InspectorClient::new(Box::new(ClientCounter::new()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let name = StringView::from(&b""[..]);
  inspector.context_created(context, 1, name, name);

  let session = inspector.connect(
    1,
    Channel::new(Box::new(ChannelCounter::new())),
    StringView::from(&b"{}"[..]),
    V8InspectorClientTrustLevel::Untrusted,
  );

  let value = eval(scope, "({ answer: 42 })").unwrap();
  let remote_object = session
    .wrap_object(
      scope,
      context,
      value,
      StringView::from(&b"rusty-v8-test"[..]),
      false,
    )
    .unwrap();
  let json = String::from_utf8(
    v8::crdtp::cbor_to_json(&remote_object.to_bytes()).unwrap(),
  )
  .unwrap();
  let object_id = json
    .split_once(r#""objectId":""#)
    .unwrap()
    .1
    .split_once('"')
    .unwrap()
    .0;

  let (unwrapped_value, unwrapped_context, object_group) = session
    .unwrap_object(scope, StringView::from(object_id.as_bytes()))
    .unwrap();
  assert!(unwrapped_value.strict_equals(value));
  assert_eq!(unwrapped_context, context);
  assert_eq!(object_group.unwrap().string().to_string(), "rusty-v8-test");

  let error = session
    .unwrap_object(scope, StringView::from(&b"invalid"[..]))
    .unwrap_err();
  assert_eq!(
    error.unwrap().string().to_string(),
    "Invalid remote object id"
  );

  inspector.context_destroyed(context);
}

#[test]
fn inspector_value_subtype() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;

  struct Client;

  impl V8InspectorClientImpl for Client {
    fn value_subtype<'s>(
      &self,
      scope: &mut v8::PinScope<'s, '_>,
      value: v8::Local<'s, v8::Value>,
    ) -> Option<v8::UniquePtr<StringBuffer>> {
      v8::tc_scope!(let scope, scope);
      let object = value.to_object(scope)?;
      let key = v8::String::new(scope, "__rusty_v8_value_subtype")?;
      if object.get(scope, key.into())?.is_true() {
        Some(StringBuffer::create(StringView::from(&b"node"[..])))
      } else {
        None
      }
    }

    fn description_for_value_subtype<'s>(
      &self,
      scope: &mut v8::PinScope<'s, '_>,
      value: v8::Local<'s, v8::Value>,
    ) -> Option<v8::UniquePtr<StringBuffer>> {
      v8::tc_scope!(let scope, scope);
      let object = value.to_object(scope)?;
      let key = v8::String::new(scope, "__rusty_v8_value_description")?;
      if object.get(scope, key.into())?.is_true() {
        Some(StringBuffer::create(StringView::from(
          &b"marked object"[..],
        )))
      } else {
        None
      }
    }
  }

  let inspector_client = V8InspectorClient::new(Box::new(Client));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  eval(
    scope,
    r#"
      globalThis.marked = {
        __rusty_v8_value_subtype: true,
        __rusty_v8_value_description: true,
      };
      globalThis.defaultDescription = {
        __rusty_v8_value_subtype: true,
      };
    "#,
  )
  .unwrap();

  let name_view = StringView::from(&b""[..]);
  let aux_data_view = StringView::from(&b"{\"isDefault\": true}"[..]);
  inspector.context_created(context, 1, name_view, aux_data_view);

  let channel = ChannelCounter::new();
  let session = inspector.connect(
    1,
    Channel::new(Box::new(channel.clone())),
    StringView::from(&b"{}"[..]),
    V8InspectorClientTrustLevel::Untrusted,
  );

  session.dispatch_protocol_message(StringView::from(
    &br#"{"id":1,"method":"Runtime.evaluate","params":{"expression":"marked","contextId":1}}"#[..],
  ));
  session.dispatch_protocol_message(StringView::from(
    &br#"{"id":2,"method":"Runtime.evaluate","params":{"expression":"defaultDescription","contextId":1}}"#[..],
  ));
  session.dispatch_protocol_message(StringView::from(
    &br#"{"id":3,"method":"Runtime.evaluate","params":{"expression":"({})","contextId":1}}"#[..],
  ));

  {
    let state = channel.state.borrow();
    assert_eq!(state.responses.len(), 3);
    assert!(state.responses[0].contains(r#""subtype":"node""#));
    assert!(state.responses[0].contains(r#""description":"marked object""#));
    // V8 drops the custom subtype when the client supplies no description.
    assert!(state.responses[1].contains(r#""description":"Object""#));
    assert!(!state.responses[1].contains(r#""subtype""#));
    assert!(state.responses[2].contains(r#""description":"Object""#));
    assert!(!state.responses[2].contains(r#""subtype""#));
  }

  inspector.context_destroyed(context);
}

#[test]
fn inspector_inspected_object_round_trip() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;

  let inspector_client = V8InspectorClient::new(Box::new(ClientCounter::new()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  let value = eval(scope, "({ answer: 42 })").unwrap();
  let value = v8::Global::new(scope, value);

  let name = StringView::from(&b""[..]);
  let aux_data = StringView::from(&b"{\"isDefault\": true}"[..]);
  inspector.context_created(context, 1, name, aux_data);

  let channel = ChannelCounter::new();
  let session = inspector.connect(
    1,
    Channel::new(Box::new(channel.clone())),
    StringView::from(&b"{}"[..]),
    V8InspectorClientTrustLevel::FullyTrusted,
  );
  let drop_count = Arc::new(AtomicUsize::new(0));
  session.add_inspected_object(Inspectable::new(Box::new(TestInspectable {
    value,
    drop_count: drop_count.clone(),
  })));

  session.dispatch_protocol_message(StringView::from(
    &br#"{"id":1,"method":"Runtime.evaluate","params":{"expression":"$0.answer","contextId":1,"includeCommandLineAPI":true}}"#[..],
  ));

  {
    let state = channel.state.borrow();
    assert_eq!(state.responses.len(), 1);
    assert!(state.responses[0].contains(r#""value":42"#));
  }

  assert_eq!(drop_count.load(Ordering::SeqCst), 0);
  drop(session);
  assert_eq!(drop_count.load(Ordering::SeqCst), 1);
  drop(inspector);
  assert_eq!(drop_count.load(Ordering::SeqCst), 1);
}

#[test]
fn inspector_inspectable_drops_rust_impl_when_not_added() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;

  v8::scope!(let scope, isolate);
  let value: v8::Local<v8::Value> = v8::undefined(scope).into();
  let value = v8::Global::new(scope, value);
  let drop_count = Arc::new(AtomicUsize::new(0));
  let inspectable = Inspectable::new(Box::new(TestInspectable {
    value,
    drop_count: drop_count.clone(),
  }));

  assert_eq!(drop_count.load(Ordering::SeqCst), 0);
  drop(inspectable);
  assert_eq!(drop_count.load(Ordering::SeqCst), 1);
}

#[test]
fn inspector_inspected_object_drops_rust_impl_when_evicted() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;

  let inspector_client = V8InspectorClient::new(Box::new(ClientCounter::new()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let name = StringView::from(&b""[..]);
  inspector.context_created(context, 1, name, name);

  let session = inspector.connect(
    1,
    Channel::new(Box::new(ChannelCounter::new())),
    StringView::from(&b"{}"[..]),
    V8InspectorClientTrustLevel::Untrusted,
  );

  // V8 retains five inspected objects for $0 through $4, so adding a sixth
  // evicts the oldest one.
  let mut drop_counts = Vec::new();
  for number in 0..6 {
    let value: v8::Local<v8::Value> = v8::Integer::new(scope, number).into();
    let drop_count = Arc::new(AtomicUsize::new(0));
    session.add_inspected_object(Inspectable::new(Box::new(TestInspectable {
      value: v8::Global::new(scope, value),
      drop_count: drop_count.clone(),
    })));
    drop_counts.push(drop_count);
  }

  assert_eq!(drop_counts[0].load(Ordering::SeqCst), 1);
  for drop_count in &drop_counts[1..] {
    assert_eq!(drop_count.load(Ordering::SeqCst), 0);
  }
}

#[test]
fn inspector_exception_thrown() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;
  let default_client = ClientCounter::new();
  let inspector_client =
    V8InspectorClient::new(Box::new(default_client.clone()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let context_scope = v8::ContextScope::new(scope, context);

  let name = b"";
  let name_view = StringView::from(&name[..]);
  let aux_data = b"";
  let aux_data_view = StringView::from(&aux_data[..]);
  inspector.context_created(context, 1, name_view, aux_data_view);
  let channel = ChannelCounter::new();
  let state = b"{}";
  let state_view = StringView::from(&state[..]);
  let session = inspector.connect(
    1,
    Channel::new(Box::new(channel.clone())),
    state_view,
    V8InspectorClientTrustLevel::Untrusted,
  );
  let message = String::from(r#"{"id":1,"method":"Runtime.enable"}"#);
  let message = &message.into_bytes()[..];
  let string_view = StringView::from(message);
  session.dispatch_protocol_message(string_view);
  {
    let state = channel.state.borrow();
    assert_eq!(state.count_send_response, 1);
    assert_eq!(state.count_send_notification, 1);
    assert_eq!(state.count_flush_protocol_notifications, 0);
  }

  let message = "test exception".to_string();
  let message = &message.into_bytes()[..];
  let message_string_view = StringView::from(message);
  let detailed_message = "detailed message".to_string();
  let detailed_message = &detailed_message.into_bytes()[..];
  let detailed_message_string_view = StringView::from(detailed_message);
  let url = "file://exception.js".to_string();
  let url = &url.into_bytes()[..];
  let url_string_view = StringView::from(url);
  let exception_msg =
    v8::String::new(&context_scope, "This is a test error").unwrap();
  let exception = v8::Exception::error(&context_scope, exception_msg);
  let stack_trace = v8::Exception::get_stack_trace(&context_scope, exception);
  let stack_trace_ptr = inspector.create_stack_trace(stack_trace);
  let _id = inspector.exception_thrown(
    context,
    message_string_view,
    exception,
    detailed_message_string_view,
    url_string_view,
    1,
    1,
    stack_trace_ptr,
    1,
  );

  assert_eq!(channel.state.borrow().count_send_notification, 2);
  let notification =
    channel.state.borrow().notifications.get(1).unwrap().clone();
  // Untrusted sessions report isolate id 0 in object ids since V8 15.8.
  let expected_notification = "{\"method\":\"Runtime.exceptionThrown\",\"params\":{\"timestamp\":0,\"exceptionDetails\":{\"exceptionId\":1,\"text\":\"test exception\",\"lineNumber\":0,\"columnNumber\":0,\"scriptId\":\"1\",\"url\":\"file://exception.js\",\"exception\":{\"type\":\"object\",\"subtype\":\"error\",\"className\":\"Error\",\"description\":\"Error: This is a test error\",\"objectId\":\"0.1.1\",\"preview\":{\"type\":\"object\",\"subtype\":\"error\",\"description\":\"Error: This is a test error\",\"overflow\":false,\"properties\":[{\"name\":\"stack\",\"type\":\"string\",\"value\":\"Error: This is a test error\"},{\"name\":\"message\",\"type\":\"string\",\"value\":\"This is a test error\"}]}},\"executionContextId\":1}}}";
  assert_eq!(notification, expected_notification);
}

#[test]
fn inspector_schedule_pause_on_next_statement() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;
  let client = ClientCounter::new();
  let inspector_client = V8InspectorClient::new(Box::new(client.clone()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let channel = ChannelCounter::new();
  let state = b"{}";
  let state_view = StringView::from(&state[..]);
  let session = inspector.connect(
    1,
    Channel::new(Box::new(channel.clone())),
    state_view,
    V8InspectorClientTrustLevel::FullyTrusted,
  );

  let name = b"";
  let name_view = StringView::from(&name[..]);
  let aux_data = StringView::from(&name[..]);
  inspector.context_created(context, 1, name_view, aux_data);

  // In order for schedule_pause_on_next_statement to work, it seems you need
  // to first enable the debugger.
  let message = String::from(r#"{"id":1,"method":"Debugger.enable"}"#);
  let message = &message.into_bytes()[..];
  let message = StringView::from(message);
  session.dispatch_protocol_message(message);

  // The following commented out block seems to act similarly to
  // schedule_pause_on_next_statement. I'm not sure if they have the exact same
  // effect tho.
  //   let message = String::from(r#"{"id":2,"method":"Debugger.pause"}"#);
  //   let message = &message.into_bytes()[..];
  //   let message = StringView::from(message);
  //   session.dispatch_protocol_message(&message);
  let reason = b"";
  let reason = StringView::from(&reason[..]);
  let detail = b"";
  let detail = StringView::from(&detail[..]);
  session.schedule_pause_on_next_statement(reason, detail);

  {
    let state = channel.state.borrow();
    assert_eq!(state.count_send_response, 1);
    assert_eq!(state.count_send_notification, 0);
    assert_eq!(state.count_flush_protocol_notifications, 0);
    let client_state = client.state.borrow();
    assert_eq!(client_state.count_run_message_loop_on_pause, 0);
    assert_eq!(client_state.count_quit_message_loop_on_pause, 0);
    assert_eq!(client_state.count_run_if_waiting_for_debugger, 0);
  }

  let r = eval(scope, "1+2").unwrap();
  assert!(r.is_number());

  {
    let state = channel.state.borrow();
    assert_eq!(state.count_send_response, 1);
    assert_eq!(state.count_send_notification, 3);
    assert_eq!(state.count_flush_protocol_notifications, 1);
    let client_state = client.state.borrow();
    assert_eq!(client_state.count_run_message_loop_on_pause, 1);
    assert_eq!(client_state.count_quit_message_loop_on_pause, 0);
    assert_eq!(client_state.count_run_if_waiting_for_debugger, 0);
    assert_ne!(client_state.count_generate_unique_id, 0);
  }
}

#[test]
fn inspector_cancel_pause_on_next_statement() {
  // Schedule a pause, then cancel it before any JS runs — the inspector
  // must not enter run_message_loop_on_pause for the next script.
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;
  let client = ClientCounter::new();
  let inspector_client = V8InspectorClient::new(Box::new(client.clone()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let channel = ChannelCounter::new();
  let state = b"{}";
  let state_view = StringView::from(&state[..]);
  let session = inspector.connect(
    1,
    Channel::new(Box::new(channel.clone())),
    state_view,
    V8InspectorClientTrustLevel::FullyTrusted,
  );

  let name = b"";
  let name_view = StringView::from(&name[..]);
  let aux_data = StringView::from(&name[..]);
  inspector.context_created(context, 1, name_view, aux_data);

  let message = String::from(r#"{"id":1,"method":"Debugger.enable"}"#);
  let message = &message.into_bytes()[..];
  let message = StringView::from(message);
  session.dispatch_protocol_message(message);

  let reason = b"";
  let reason = StringView::from(&reason[..]);
  let detail = b"";
  let detail = StringView::from(&detail[..]);
  session.schedule_pause_on_next_statement(reason, detail);
  session.cancel_pause_on_next_statement();

  let r = eval(scope, "1+2").unwrap();
  assert!(r.is_number());

  // Cancelled before any statement ran, so the debugger must not have
  // entered the nested message loop.
  let client_state = client.state.borrow();
  assert_eq!(client_state.count_run_message_loop_on_pause, 0);
  assert_eq!(client_state.count_quit_message_loop_on_pause, 0);
}

#[test]
fn inspector_async_task_smoke() {
  // Smoke test: just call the new async-task / idle bindings to make sure
  // the C++ symbols link and the round-trip doesn't crash. Asserting that
  // the resulting Debugger.paused payload carries an asyncStackTrace would
  // require driving a full Debugger.enable +
  // Debugger.setAsyncCallStackDepth flow; that lives in higher-level
  // embedder tests (e.g. deno's node_compat suite).
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;
  let client = ClientCounter::new();
  let inspector_client = V8InspectorClient::new(Box::new(client.clone()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  let task_name = b"my task";
  let task_name_view = StringView::from(&task_name[..]);
  let task_id: i32 = 1;
  let task_ptr = &task_id as *const i32 as *const std::ffi::c_void;

  inspector.idle_started();
  // SAFETY: task_id outlives the call sequence below; no other thread
  // touches the inspector.
  unsafe {
    inspector.async_task_scheduled(task_name_view, task_ptr, false);
    inspector.async_task_started(task_ptr);
    inspector.async_task_finished(task_ptr);
    inspector.async_task_canceled(task_ptr);
  }
  inspector.all_async_tasks_canceled();
  inspector.idle_finished();
}

#[test]
fn inspector_console_api_message() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;

  #[derive(Clone)]
  struct Client {
    messages: Rc<RefCell<Vec<String>>>,
  }

  impl Client {
    fn new() -> Self {
      Self {
        messages: Rc::new(RefCell::new(Vec::new())),
      }
    }
  }

  impl V8InspectorClientImpl for Client {
    fn console_api_message(
      &self,
      _context_group_id: i32,
      _level: i32,
      message: &StringView,
      _url: &StringView,
      _line_number: u32,
      _column_number: u32,
      _stack_trace: &mut V8StackTrace,
    ) {
      self.messages.borrow_mut().push(message.to_string());
    }
  }

  let client = Client::new();
  let inspector_client = V8InspectorClient::new(Box::new(client.clone()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let name = b"";
  let name_view = StringView::from(&name[..]);
  let aux_data = b"{\"isDefault\": true}";
  let aux_data_view = StringView::from(&aux_data[..]);
  inspector.context_created(context, 1, name_view, aux_data_view);

  let source = r#"
    console.log("one");
    console.error("two");
    console.trace("three");
  "#;
  let _ = eval(scope, source).unwrap();
  assert_eq!(
    client.messages.borrow().as_slice(),
    &["one", "two", "three"]
  );
}

#[test]
fn context_from_object_template() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let object_templ = v8::ObjectTemplate::new(scope);
    let function_templ = v8::FunctionTemplate::new(scope, fortytwo_callback);
    let name = v8::String::new(scope, "f").unwrap();
    object_templ.set(name.into(), function_templ.into());
    let context = v8::Context::new(
      scope,
      v8::ContextOptions {
        global_template: Some(object_templ),
        ..Default::default()
      },
    );
    let scope = &mut v8::ContextScope::new(scope, context);
    let actual = eval(scope, "f()").unwrap();
    let expected = v8::Integer::new(scope, 42);
    assert!(expected.strict_equals(actual));
  }
}

#[test]
fn take_heap_snapshot() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = r#"
      {
        class Eyecatcher {}
        const eyecatchers = globalThis.eyecatchers = [];
        for (let i = 0; i < 1e4; i++) eyecatchers.push(new Eyecatcher);
      }
    "#;
    let _ = eval(scope, source).unwrap();
    let mut vec = Vec::<u8>::new();
    scope.take_heap_snapshot(|chunk| {
      vec.extend_from_slice(chunk);
      true
    });
    let s = std::str::from_utf8(&vec).unwrap();
    assert!(s.contains("Eyecatcher"));
  }
}

#[test]
fn get_constructor_name() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  fn check_ctor_name(
    scope: &mut v8::PinScope,
    script: &str,
    expected_name: &str,
  ) {
    let val = eval(scope, script).unwrap();
    let obj: v8::Local<v8::Object> = val.try_into().unwrap();
    assert_eq!(
      obj.get_constructor_name().to_rust_string_lossy(scope),
      expected_name
    );
  }

  let code = r#"
  function Parent() {};
  function Child() {};
  Child.prototype = new Parent();
  Child.prototype.constructor = Child;
  var outer = { inner: (0, function() { }) };
  var p = new Parent();
  var c = new Child();
  var x = new outer.inner();
  var proto = Child.prototype;
  "#;
  eval(scope, code).unwrap();
  check_ctor_name(scope, "p", "Parent");
  check_ctor_name(scope, "c", "Child");
  check_ctor_name(scope, "x", "outer.inner");
  check_ctor_name(scope, "proto", "Parent");
}

#[test]
fn get_property_attributes() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let obj = eval(scope, "({ a: 1 })").unwrap();
  let obj = obj.to_object(scope).unwrap();
  let key = v8::String::new(scope, "a").unwrap();
  let attrs = obj.get_property_attributes(scope, key.into()).unwrap();
  assert!(!attrs.is_read_only());
  assert!(!attrs.is_dont_enum());
  assert!(!attrs.is_dont_delete());
  assert!(attrs.is_none());
  let real_prop = obj.get_real_named_property(scope, key.into()).unwrap();
  assert!(real_prop.is_number());
  let real_prop_attrs = obj
    .get_real_named_property_attributes(scope, key.into())
    .unwrap();
  assert!(!real_prop_attrs.is_read_only());
  assert!(!real_prop_attrs.is_dont_enum());
  assert!(!real_prop_attrs.is_dont_delete());
  assert!(real_prop_attrs.is_none());

  // doesn't exist
  let key = v8::String::new(scope, "b").unwrap();
  let attrs = obj.get_property_attributes(scope, key.into()).unwrap();
  assert!(attrs.is_none());

  // exception
  let key = eval(scope, "({ toString() { throw 'foo' } })").unwrap();
  v8::tc_scope!(let tc, scope);

  assert!(obj.get_property_attributes(tc, key).is_none());
  assert!(tc.has_caught());
}

#[test]
fn get_own_property_descriptor() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let obj = eval(scope, "({ a: 1 })").unwrap();
  let obj = obj.to_object(scope).unwrap();
  let key = v8::String::new(scope, "a").unwrap();
  let desc = obj.get_own_property_descriptor(scope, key.into()).unwrap();
  let desc = desc.to_object(scope).unwrap();

  let value_key = v8::String::new(scope, "value").unwrap();
  let value = desc.get(scope, value_key.into()).unwrap();
  assert!(value.is_number());

  let writable_key = v8::String::new(scope, "writable").unwrap();
  let writable = desc.get(scope, writable_key.into()).unwrap();
  assert!(writable.is_boolean());
  assert!(writable.boolean_value(scope));

  let enumerable_key = v8::String::new(scope, "enumerable").unwrap();
  let enumerable = desc.get(scope, enumerable_key.into()).unwrap();
  assert!(enumerable.is_boolean());
  assert!(enumerable.boolean_value(scope));

  let configurable_key = v8::String::new(scope, "configurable").unwrap();
  let configurable = desc.get(scope, configurable_key.into()).unwrap();
  assert!(configurable.is_boolean());

  let get_key = v8::String::new(scope, "get").unwrap();
  let get = desc.get(scope, get_key.into()).unwrap();
  assert!(get.is_undefined());

  let set_key = v8::String::new(scope, "set").unwrap();
  let set = desc.get(scope, set_key.into()).unwrap();
  assert!(set.is_undefined());

  // doesn't exist
  let b_key = v8::String::new(scope, "b").unwrap();
  let desc = obj
    .get_own_property_descriptor(scope, b_key.into())
    .unwrap();
  assert!(desc.is_undefined());
}

#[test]
fn preview_entries() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    let obj = eval(
      scope,
      "var set = new Set([1,2,3]); set.delete(1); set.keys()",
    )
    .unwrap();
    let obj = obj.to_object(scope).unwrap();
    let (preview, is_key_value) = obj.preview_entries(scope);
    let preview = preview.unwrap();
    assert!(!is_key_value);
    assert_eq!(preview.length(), 2);
    assert_eq!(
      preview
        .get_index(scope, 0)
        .unwrap()
        .number_value(scope)
        .unwrap(),
      2.0
    );
    assert_eq!(
      preview
        .get_index(scope, 1)
        .unwrap()
        .number_value(scope)
        .unwrap(),
      3.0
    );
  }

  {
    let obj = eval(
      scope,
      "var set = new Set([1,2,3]); set.delete(2); set.entries()",
    )
    .unwrap();
    let obj = obj.to_object(scope).unwrap();
    let (preview, is_key_value) = obj.preview_entries(scope);
    let preview = preview.unwrap();
    assert!(is_key_value);
    assert_eq!(preview.length(), 4);
    let first = preview
      .get_index(scope, 0)
      .unwrap()
      .number_value(scope)
      .unwrap();
    let second = preview
      .get_index(scope, 2)
      .unwrap()
      .number_value(scope)
      .unwrap();
    assert_eq!(first, 1.0);
    assert_eq!(second, 3.0);
    assert_eq!(
      first,
      preview
        .get_index(scope, 1)
        .unwrap()
        .number_value(scope)
        .unwrap(),
    );
    assert_eq!(
      second,
      preview
        .get_index(scope, 3)
        .unwrap()
        .number_value(scope)
        .unwrap(),
    );
  }
}

#[test]
fn test_prototype_api() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let obj = v8::Object::new(scope);
    let proto_obj = v8::Object::new(scope);
    let key_local: v8::Local<v8::Value> =
      v8::String::new(scope, "test_proto_key").unwrap().into();
    let value_local: v8::Local<v8::Value> =
      v8::String::new(scope, "test_proto_value").unwrap().into();
    proto_obj.set(scope, key_local, value_local);
    obj.set_prototype(scope, proto_obj.into());

    assert!(
      obj
        .get_prototype(scope)
        .unwrap()
        .same_value(proto_obj.into())
    );

    let sub_gotten = obj.get(scope, key_local).unwrap();
    assert!(sub_gotten.is_string());
    assert_eq!(sub_gotten.to_rust_string_lossy(scope), "test_proto_value");
  }
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let obj = v8::Object::new(scope);
    let null = v8::null(scope);
    obj.set_prototype(scope, null.into());

    assert!(obj.get_prototype(scope).unwrap().is_null());
  }
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let val = eval(scope, "({ __proto__: null })").unwrap();
    let obj = val.to_object(scope).unwrap();

    assert!(obj.get_prototype(scope).unwrap().is_null());
  }
}

#[test]
fn test_map_api() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let value = eval(scope, "new Map([['r','s'],['v',8]])").unwrap();
    assert!(value.is_map());
    assert!(value == v8::Local::<v8::Map>::try_from(value).unwrap());
    assert!(value != v8::Object::new(scope));
    assert_eq!(v8::Local::<v8::Map>::try_from(value).unwrap().size(), 2);
    let map = v8::Local::<v8::Map>::try_from(value).unwrap();
    assert_eq!(map.size(), 2);
    let map_array = map.as_array(scope);
    assert_eq!(map_array.length(), 4);
    assert!(
      map_array.get_index(scope, 0).unwrap()
        == v8::String::new(scope, "r").unwrap()
    );
    assert!(
      map_array.get_index(scope, 1).unwrap()
        == v8::String::new(scope, "s").unwrap()
    );
    assert!(
      map_array.get_index(scope, 2).unwrap()
        == v8::String::new(scope, "v").unwrap()
    );
    assert!(
      map_array.get_index(scope, 3).unwrap() == v8::Number::new(scope, 8f64)
    );
  }
}

#[test]
fn test_object_get_property_names() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let js_test_str: v8::Local<v8::Value> =
    v8::String::new(scope, "test").unwrap().into();
  let js_proto_test_str: v8::Local<v8::Value> =
    v8::String::new(scope, "proto_test").unwrap().into();
  let js_test_symbol: v8::Local<v8::Value> =
    eval(scope, "Symbol('test_symbol')").unwrap();
  let js_null: v8::Local<v8::Value> = v8::null(scope).into();
  let js_sort_fn: v8::Local<v8::Function> = eval(scope, "Array.prototype.sort")
    .unwrap()
    .try_into()
    .unwrap();

  {
    let obj = v8::Object::new(scope);
    obj.set(scope, js_test_str, js_null);

    let proto_obj = v8::Object::new(scope);
    proto_obj.set(scope, js_proto_test_str, js_null);
    obj.set_prototype(scope, proto_obj.into());

    let own_props = obj
      .get_own_property_names(scope, Default::default())
      .unwrap();
    assert_eq!(own_props.length(), 1);
    assert!(own_props.get_index(scope, 0).unwrap() == js_test_str);

    let proto_props = proto_obj
      .get_own_property_names(scope, Default::default())
      .unwrap();
    assert_eq!(proto_props.length(), 1);
    assert!(proto_props.get_index(scope, 0).unwrap() == js_proto_test_str);

    let all_props = obj.get_property_names(scope, Default::default()).unwrap();
    js_sort_fn.call(scope, all_props.into(), &[]).unwrap();
    assert_eq!(all_props.length(), 2);
    assert!(all_props.get_index(scope, 0).unwrap() == js_proto_test_str);
    assert!(all_props.get_index(scope, 1).unwrap() == js_test_str);
  }

  {
    let obj = v8::Object::new(scope);
    obj.set(scope, js_test_str, js_null);
    obj.set(scope, js_test_symbol, js_null);

    let own_props = obj
      .get_own_property_names(scope, Default::default())
      .unwrap();
    assert_eq!(own_props.length(), 1);
    assert!(own_props.get_index(scope, 0).unwrap() == js_test_str);
  }

  {
    let obj = v8::Object::new(scope);
    obj.set(scope, js_test_str, js_null);
    obj.set(scope, js_test_symbol, js_null);

    let own_props = obj
      .get_property_names(
        scope,
        v8::GetPropertyNamesArgs {
          mode: v8::KeyCollectionMode::IncludePrototypes,
          property_filter: v8::PropertyFilter::ONLY_ENUMERABLE
            | v8::PropertyFilter::SKIP_SYMBOLS,
          index_filter: v8::IndexFilter::IncludeIndices,
          key_conversion: v8::KeyConversionMode::KeepNumbers,
        },
      )
      .unwrap();
    assert_eq!(own_props.length(), 1);
    assert!(own_props.get_index(scope, 0).unwrap() == js_test_str);
  }

  {
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let val = eval(scope, "({ 'a': 3, 2: 'b', '7': 'c' })").unwrap();
    let obj = val.to_object(scope).unwrap();

    {
      let own_props = obj
        .get_own_property_names(scope, Default::default())
        .unwrap();

      assert_eq!(own_props.length(), 3);

      assert!(own_props.get_index(scope, 0).unwrap().is_number());
      assert_eq!(
        own_props.get_index(scope, 0).unwrap(),
        v8::Integer::new(scope, 2)
      );

      assert!(own_props.get_index(scope, 1).unwrap().is_number());
      assert_eq!(
        own_props.get_index(scope, 1).unwrap(),
        v8::Integer::new(scope, 7)
      );

      assert!(own_props.get_index(scope, 2).unwrap().is_string());
      assert_eq!(
        own_props.get_index(scope, 2).unwrap(),
        v8::String::new(scope, "a").unwrap()
      );
    }

    {
      let own_props = obj
        .get_own_property_names(
          scope,
          v8::GetPropertyNamesArgsBuilder::new()
            .key_conversion(v8::KeyConversionMode::ConvertToString)
            .build(),
        )
        .unwrap();

      assert_eq!(own_props.length(), 3);

      assert!(own_props.get_index(scope, 0).unwrap().is_string());
      assert_eq!(
        own_props.get_index(scope, 0).unwrap(),
        v8::String::new(scope, "2").unwrap()
      );

      assert!(own_props.get_index(scope, 1).unwrap().is_string());
      assert_eq!(
        own_props.get_index(scope, 1).unwrap(),
        v8::String::new(scope, "7").unwrap()
      );

      assert!(own_props.get_index(scope, 2).unwrap().is_string());
      assert_eq!(
        own_props.get_index(scope, 2).unwrap(),
        v8::String::new(scope, "a").unwrap()
      );
    }

    {
      let own_props = obj
        .get_property_names(
          scope,
          v8::GetPropertyNamesArgsBuilder::new()
            .key_conversion(v8::KeyConversionMode::ConvertToString)
            .build(),
        )
        .unwrap();

      assert_eq!(own_props.length(), 3);

      assert!(own_props.get_index(scope, 0).unwrap().is_string());
      assert_eq!(
        own_props.get_index(scope, 0).unwrap(),
        v8::String::new(scope, "2").unwrap()
      );

      assert!(own_props.get_index(scope, 1).unwrap().is_string());
      assert_eq!(
        own_props.get_index(scope, 1).unwrap(),
        v8::String::new(scope, "7").unwrap()
      );

      assert!(own_props.get_index(scope, 2).unwrap().is_string());
      assert_eq!(
        own_props.get_index(scope, 2).unwrap(),
        v8::String::new(scope, "a").unwrap()
      );
    }
  }
}

#[test]
fn module_snapshot() {
  let _setup_guard = setup::sequential_test();

  let startup_data = {
    let mut snapshot_creator = v8::Isolate::snapshot_creator(None, None);
    {
      v8::scope!(let scope, &mut snapshot_creator);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);

      let source_text = v8::String::new(
        scope,
        "import 'globalThis.b = 42';\n\
         globalThis.a = 3",
      )
      .unwrap();
      let origin = mock_script_origin(scope, "foo.js");
      let mut source =
        v8::script_compiler::Source::new(source_text, Some(&origin));

      let module =
        v8::script_compiler::compile_module(scope, &mut source).unwrap();
      assert_eq!(v8::ModuleStatus::Uninstantiated, module.get_status());

      let script_id = module.script_id();
      assert!(script_id.is_some());

      let result = module.instantiate_module(
        scope,
        compile_specifier_as_module_resolve_callback,
      );
      assert!(result.unwrap());
      assert_eq!(v8::ModuleStatus::Instantiated, module.get_status());
      assert_eq!(script_id, module.script_id());

      let result = module.evaluate(scope);
      assert!(result.is_some());
      assert_eq!(v8::ModuleStatus::Evaluated, module.get_status());
      assert_eq!(script_id, module.script_id());

      scope.set_default_context(context);
    }
    snapshot_creator
      .create_blob(v8::FunctionCodeHandling::Keep)
      .unwrap()
  };
  assert!(!startup_data.is_empty());
  {
    let params = v8::Isolate::create_params().snapshot_blob(startup_data);
    let isolate = &mut v8::Isolate::new(params);
    {
      v8::scope!(let scope, isolate);

      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);

      let true_val = v8::Boolean::new(scope, true).into();

      let result = eval(scope, "a === 3").unwrap();
      assert!(result.same_value(true_val));

      let result = eval(scope, "b === 42").unwrap();
      assert!(result.same_value(true_val));
    }
  }
}

#[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
#[derive(Default)]
struct TestHeapLimitState {
  near_heap_limit_callback_calls: u64,
}

#[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
extern "C" fn heap_limit_callback(
  data: *mut c_void,
  current_heap_limit: usize,
  _initial_heap_limit: usize,
) -> usize {
  let state = unsafe { &mut *(data as *mut TestHeapLimitState) };
  state.near_heap_limit_callback_calls += 1;
  current_heap_limit * 2 // Avoid V8 OOM.
}

// This test might fail due to a bug in V8. The upstream bug report is at
// https://bugs.chromium.org/p/v8/issues/detail?id=10843.
#[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
#[test]
fn heap_limits() {
  let _setup_guard = setup::parallel_test();

  let params = v8::CreateParams::default().heap_limits(0, 10 << 20); // 10 MB.
  let isolate = &mut v8::Isolate::new(params);

  let mut test_state = TestHeapLimitState::default();
  let state_ptr = &mut test_state as *mut _ as *mut c_void;
  isolate.add_near_heap_limit_callback(heap_limit_callback, state_ptr);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // Allocate JavaScript arrays until V8 calls the near-heap-limit callback.
  // It takes about 50-200k iterations of this loop to get to that point.
  for _ in 0..1_000_000 {
    eval(
      scope,
      r#"
        "hello 🦕 world"
          .repeat(10)
          .split("🦕")
          .map((s) => s.repeat(100).split("o"))
        "#,
    )
    .unwrap();
    if test_state.near_heap_limit_callback_calls > 0 {
      break;
    }
  }
  assert_eq!(1, test_state.near_heap_limit_callback_calls);
}

#[test]
fn resource_constraints() {
  let _setup_guard = setup::parallel_test();

  // Test setting and getting individual resource constraint values.
  let params = v8::CreateParams::default()
    .set_max_old_generation_size_in_bytes(128 * 1024 * 1024)
    .set_max_young_generation_size_in_bytes(16 * 1024 * 1024)
    .set_code_range_size_in_bytes(64 * 1024 * 1024)
    .set_initial_old_generation_size_in_bytes(8 * 1024 * 1024)
    .set_initial_young_generation_size_in_bytes(2 * 1024 * 1024);

  assert_eq!(params.max_old_generation_size_in_bytes(), 128 * 1024 * 1024);
  assert_eq!(
    params.max_young_generation_size_in_bytes(),
    16 * 1024 * 1024
  );
  assert_eq!(params.code_range_size_in_bytes(), 64 * 1024 * 1024);
  assert_eq!(
    params.initial_old_generation_size_in_bytes(),
    8 * 1024 * 1024
  );
  assert_eq!(
    params.initial_young_generation_size_in_bytes(),
    2 * 1024 * 1024
  );

  // Default stack_limit should be null.
  assert!(params.stack_limit().is_null());

  // Verify that an isolate can be created with these constraints.
  let isolate = &mut v8::Isolate::new(params);
  let s = isolate.get_heap_statistics();
  // The heap limit should reflect the configured max old generation size.
  // V8 may round or adjust the value, but it should be close.
  assert!(s.heap_size_limit() > 0);
}

#[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
#[test]
fn resource_constraints_near_heap_limit() {
  let _setup_guard = setup::parallel_test();

  // Use individual resource constraint setters to limit the old generation
  // to 8 MB (similar to heap_limits test but using the new API).
  let params = v8::CreateParams::default()
    .set_max_old_generation_size_in_bytes(8 * 1024 * 1024);
  let isolate = &mut v8::Isolate::new(params);

  let mut test_state = TestHeapLimitState::default();
  let state_ptr = &mut test_state as *mut _ as *mut c_void;
  isolate.add_near_heap_limit_callback(heap_limit_callback, state_ptr);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  for _ in 0..1_000_000 {
    eval(
      scope,
      r#"
        "hello 🦕 world"
          .repeat(10)
          .split("🦕")
          .map((s) => s.repeat(100).split("o"))
        "#,
    )
    .unwrap();
    if test_state.near_heap_limit_callback_calls > 0 {
      break;
    }
  }
  assert_eq!(1, test_state.near_heap_limit_callback_calls);
}

// Same as heap_limits()
#[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
#[test]
fn heap_statistics() {
  let _setup_guard = setup::parallel_test();

  let params = v8::CreateParams::default().heap_limits(0, 10 << 20); // 10 MB.
  let isolate = &mut v8::Isolate::new(params);

  let s = isolate.get_heap_statistics();

  assert!(s.used_heap_size() > 0);
  assert!(s.total_heap_size() > 0);
  assert!(s.total_heap_size() >= s.used_heap_size());
  assert!(s.heap_size_limit() > 0);
  assert!(s.heap_size_limit() >= s.total_heap_size());

  assert!(s.malloced_memory() > 0);
  assert!(s.peak_malloced_memory() > 0);
  // This invariant broke somewhere between V8 versions 8.6.337 and 8.7.25.
  // TODO(piscisaureus): re-enable this assertion when the underlying V8 bug is
  // fixed.
  // assert!(s.peak_malloced_memory() >= s.malloced_memory());

  assert_eq!(s.used_global_handles_size(), 0);
  assert_eq!(s.total_global_handles_size(), 0);
  assert_eq!(s.number_of_native_contexts(), 0);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let local = eval(scope, "").unwrap();
  let _global = v8::Global::new(scope, local);

  let s = scope.get_heap_statistics();

  assert_ne!(s.used_global_handles_size(), 0);
  assert_ne!(s.total_global_handles_size(), 0);
  assert_ne!(s.number_of_native_contexts(), 0);
  assert!(s.total_allocated_bytes() > 0);
}

#[test]
fn heap_code_statistics() {
  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());

  // Before running any code, statistics should still be available.
  let s = isolate
    .get_heap_code_and_metadata_statistics()
    .expect("get_heap_code_and_metadata_statistics should succeed");

  // Before running any code, code_and_metadata_size may or may not be > 0
  // depending on the platform and V8 version.
  // external_script_source_size and cpu_profiler_metadata_size start at 0.
  assert_eq!(s.external_script_source_size(), 0);
  assert_eq!(s.cpu_profiler_metadata_size(), 0);

  // Run some JS to generate bytecode.
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    eval(scope, "function foo() { return 1 + 2; } foo();").unwrap();
  }

  let s2 = isolate
    .get_heap_code_and_metadata_statistics()
    .expect("get_heap_code_and_metadata_statistics should succeed");

  // After compiling code, bytecode_and_metadata_size should increase.
  assert!(s2.bytecode_and_metadata_size() > 0);
  // code_and_metadata_size tracks JIT-compiled code, which may be 0 if V8
  // only uses the interpreter for simple scripts.
  assert!(s2.code_and_metadata_size() >= s.code_and_metadata_size());
}

#[test]
fn low_memory_notification() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  isolate.low_memory_notification();
}

#[test]
fn set_idle() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  // Toggling the idle state must not affect the ability to run code.
  isolate.set_idle(true);
  isolate.set_idle(false);

  v8::scope!(let scope, &mut isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  let value = eval(scope, "1 + 1").unwrap();
  assert_eq!(value.uint32_value(scope).unwrap(), 2);
}

#[test]
fn cpu_profiler_bindings() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  isolate.use_detailed_source_positions_for_profiling();

  v8::scope!(let scope, &mut isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // Collecting a sample without any profiler attached is a no-op but must be
  // safe to call, both with and without a trace id.
  scope.collect_cpu_profiler_sample(None);
  scope.collect_cpu_profiler_sample(Some(42));

  let value = eval(scope, "1 + 1").unwrap();
  assert_eq!(value.uint32_value(scope).unwrap(), 2);
}

// Clippy thinks the return value doesn't need to be an Option, it's unaware
// of the mapping that MapFnFrom<F> does for ResolveModuleCallback.
#[allow(clippy::unnecessary_wraps)]
fn synthetic_evaluation_steps<'s>(
  context: v8::Local<'s, v8::Context>,
  module: v8::Local<v8::Module>,
) -> Option<v8::Local<'s, v8::Value>> {
  v8::callback_scope!(unsafe scope, context);
  let mut set = |name, value| {
    let name = v8::String::new(scope, name).unwrap();
    let value = v8::Number::new(scope, value).into();
    module
      .set_synthetic_module_export(scope, name, value)
      .unwrap();
  };
  set("a", 1.0);
  set("b", 2.0);

  {
    let scope = std::pin::pin!(v8::TryCatch::new(scope));
    let mut scope = scope.init();

    let name = v8::String::new(&scope, "does not exist").unwrap();
    let value = v8::undefined(&scope).into();
    assert!(
      module
        .set_synthetic_module_export(&mut scope, name, value)
        .is_none()
    );
    assert!(scope.has_caught());
    scope.reset();
  }

  // V8 requires the evaluation steps to return a resolved promise.
  let resolver = v8::PromiseResolver::new(scope).unwrap();
  let undefined = v8::undefined(scope);
  resolver.resolve(scope, undefined.into()).unwrap();
  Some(resolver.get_promise(scope).into())
}

#[test]
fn synthetic_module() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let export_names = [
    v8::String::new(scope, "a").unwrap(),
    v8::String::new(scope, "b").unwrap(),
  ];
  let module_name = v8::String::new(scope, "synthetic module").unwrap();
  let module = v8::Module::create_synthetic_module(
    scope,
    module_name,
    &export_names,
    synthetic_evaluation_steps,
  );
  assert!(!module.is_source_text_module());
  assert!(module.is_synthetic_module());
  assert!(module.script_id().is_none());
  assert_eq!(module.get_status(), v8::ModuleStatus::Uninstantiated);

  module
    .instantiate_module(scope, unexpected_module_resolve_callback)
    .unwrap();
  assert_eq!(module.get_status(), v8::ModuleStatus::Instantiated);
  assert!(!module.is_graph_async());

  module.evaluate(scope).unwrap();
  assert_eq!(module.get_status(), v8::ModuleStatus::Evaluated);

  let ns =
    v8::Local::<v8::Object>::try_from(module.get_module_namespace()).unwrap();

  let check = |name, value| {
    let name = v8::String::new(scope, name).unwrap().into();
    let value = v8::Number::new(scope, value).into();
    assert!(ns.get(scope, name).unwrap().strict_equals(value));
  };
  check("a", 1.0);
  check("b", 2.0);
}

#[test]
fn static_source_phase_import() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let module = create_module(
    scope,
    "import source mod from 'z'; export default mod;",
    None,
    v8::script_compiler::CompileOptions::NoCompileOptions,
  );

  let obj = eval(scope, "new WebAssembly.Module(new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]))").unwrap().cast::<v8::Object>();

  context.set_slot(Rc::new(v8::Global::new(scope, obj)));

  fn resolve_source<'s>(
    context: v8::Local<'s, v8::Context>,
    _specifier: v8::Local<'s, v8::String>,
    _import_attributes: v8::Local<'s, v8::FixedArray>,
    _referrer: v8::Local<'s, v8::Module>,
  ) -> Option<v8::Local<'s, v8::Object>> {
    v8::callback_scope!(unsafe scope, context);
    let global =
      Rc::into_inner(context.remove_slot::<v8::Global<v8::Object>>().unwrap())
        .unwrap();
    Some(v8::Local::new(scope, global))
  }

  module
    .instantiate_module2(
      scope,
      unexpected_module_resolve_callback,
      resolve_source,
    )
    .unwrap();
  module.evaluate(scope).unwrap();

  let ns = module.get_module_namespace().cast::<v8::Object>();
  let default = v8::String::new(scope, "default").unwrap();
  assert_eq!(obj, ns.get(scope, default.into()).unwrap());
}

#[test]
fn dynamic_source_phase_import() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let obj = eval(scope, "new WebAssembly.Module(new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]))").unwrap().cast::<v8::Object>();

  context.set_slot(Rc::new(v8::Global::new(scope, obj)));

  fn dynamic_import_cb<'s>(
    _scope: &mut v8::PinScope<'s, '_>,
    _host_defined_options: v8::Local<'s, v8::Data>,
    _resource_name: v8::Local<'s, v8::Value>,
    _specifier: v8::Local<'s, v8::String>,
    _import_attributes: v8::Local<'s, v8::FixedArray>,
  ) -> Option<v8::Local<'s, v8::Promise>> {
    unreachable!()
  }

  fn dynamic_import_phase_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _host_defined_options: v8::Local<'s, v8::Data>,
    _resource_name: v8::Local<'s, v8::Value>,
    _specifier: v8::Local<'s, v8::String>,
    phase: v8::ModuleImportPhase,
    _import_attributes: v8::Local<'s, v8::FixedArray>,
  ) -> Option<v8::Local<'s, v8::Promise>> {
    assert_eq!(phase, v8::ModuleImportPhase::kSource);

    let resolver = v8::PromiseResolver::new(scope).unwrap();

    let context = scope.get_current_context();
    let global =
      Rc::into_inner(context.remove_slot::<v8::Global<v8::Object>>().unwrap())
        .unwrap();
    let obj = v8::Local::new(scope, global);
    resolver.resolve(scope, obj.into());

    Some(resolver.get_promise(scope))
  }

  scope.set_host_import_module_dynamically_callback(dynamic_import_cb);
  scope.set_host_import_module_with_phase_dynamically_callback(
    dynamic_import_phase_cb,
  );

  let promise = eval(scope, "import.source('a')")
    .unwrap()
    .cast::<v8::Promise>();
  eprintln!("{}", promise.result(scope).to_rust_string_lossy(scope));
  assert_eq!(obj, promise.result(scope));
}

#[allow(clippy::float_cmp)]
#[test]
fn date() {
  let time = 1_291_404_900_000.; // 2010-12-03 20:35:00 - Mees <3

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let date = v8::Date::new(scope, time).unwrap();
  assert_eq!(date.value_of(), time);

  let key = v8::String::new(scope, "d").unwrap();
  context.global(scope).set(scope, key.into(), date.into());

  let result = eval(scope, "d.toISOString()").unwrap();
  let result = result.to_string(scope).unwrap();
  let result = result.to_rust_string_lossy(scope);
  assert_eq!(result, "2010-12-03T19:35:00.000Z");

  // V8 chops off fractions.
  let date = v8::Date::new(scope, std::f64::consts::PI).unwrap();
  assert_eq!(date.value_of(), 3.0);
  assert_eq!(date.number_value(scope).unwrap(), 3.0);
}

#[test]
fn date_to_string() {
  let time = 1_291_404_900_000.; // 2010-12-03 19:35:00 UTC

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let date = v8::Date::new(scope, time).unwrap();

  assert_eq!(
    date.to_iso_string(scope).to_rust_string_lossy(scope),
    "2010-12-03T19:35:00.000Z"
  );
  assert_eq!(
    date.to_utc_string(scope).to_rust_string_lossy(scope),
    "Fri, 03 Dec 2010 19:35:00 GMT"
  );
}

#[test]
fn date_parse() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let source = v8::String::new(scope, "2010-12-03T19:35:00.000Z").unwrap();
  let date = v8::Date::parse(scope, source).unwrap();
  assert_eq!(date.value_of(), 1_291_404_900_000.);
  assert_eq!(
    date.to_iso_string(scope).to_rust_string_lossy(scope),
    "2010-12-03T19:35:00.000Z"
  );

  // An unparsable string yields a Date whose value is NaN rather than an
  // empty handle.
  let source = v8::String::new(scope, "not a date at all").unwrap();
  let date = v8::Date::parse(scope, source).unwrap();
  assert!(date.value_of().is_nan());

  // Stringifying a NaN date does not throw the way JS `toISOString()` does,
  // and does not return an empty handle either, so the conversions below are
  // infallible.
  assert_eq!(
    date.to_iso_string(scope).to_rust_string_lossy(scope),
    "Invalid Date"
  );
  assert_eq!(
    date.to_utc_string(scope).to_rust_string_lossy(scope),
    "Invalid Date"
  );
}

#[test]
fn symbol() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let desc = v8::String::new(scope, "a description").unwrap();

  let s = v8::Symbol::new(scope, None);
  assert!(s.description(scope) == v8::undefined(scope));

  let s = v8::Symbol::new(scope, Some(desc));
  assert!(s.description(scope) == desc);

  let s_pub = v8::Symbol::for_key(scope, desc);
  assert!(s_pub.description(scope) == desc);
  assert!(s_pub != s);

  let s_pub2 = v8::Symbol::for_key(scope, desc);
  assert!(s_pub2 != s);
  assert!(s_pub == s_pub2);

  let s_api = v8::Symbol::for_api(scope, desc);
  assert!(s_api.description(scope) == desc);
  assert!(s_api != s);
  assert!(s_api != s_pub);

  let s_api2 = v8::Symbol::for_api(scope, desc);
  assert!(s_api2 != s);
  assert!(s_api2 != s_pub);
  assert!(s_api == s_api2);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let s = eval(scope, "Symbol.asyncIterator").unwrap();
  assert!(s == v8::Symbol::get_async_iterator(scope));

  let s = eval(scope, "Symbol.dispose").unwrap();
  assert!(s == v8::Symbol::get_dispose(scope));

  let s = eval(scope, "Symbol.asyncDispose").unwrap();
  assert!(s == v8::Symbol::get_async_dispose(scope));
}

#[test]
fn private() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let p = v8::Private::new(scope, None);
  assert!(p.name(scope) == v8::undefined(scope));

  let name = v8::String::new(scope, "a name").unwrap();
  let p = v8::Private::new(scope, Some(name));
  assert!(p.name(scope) == name);

  let p_api = v8::Private::for_api(scope, Some(name));
  assert!(p_api.name(scope) == name);
  assert!(p_api != p);

  let p_api2 = v8::Private::for_api(scope, Some(name));
  assert!(p_api2 != p);
  assert!(p_api == p_api2);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let object = v8::Object::new(scope);
  let sentinel = v8::Object::new(scope).into();
  assert!(!object.has_private(scope, p).unwrap());
  assert!(object.get_private(scope, p).unwrap().is_undefined());
  // True indicates that the operation didn't throw an
  // exception, not that it found and deleted a key.
  assert!(object.delete_private(scope, p).unwrap());
  assert!(object.set_private(scope, p, sentinel).unwrap());
  assert!(object.has_private(scope, p).unwrap());
  assert!(
    object
      .get_private(scope, p)
      .unwrap()
      .strict_equals(sentinel)
  );
  assert!(object.delete_private(scope, p).unwrap());
  assert!(!object.has_private(scope, p).unwrap());
  assert!(object.get_private(scope, p).unwrap().is_undefined());
}

#[test]
fn external_onebyte_string() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  // "hello©"
  // Note that we're specifically testing a byte array that is not ASCII nor
  // UTF-8, but is valid Latin-1. V8's one-byte strings accept Latin-1 and we
  // need to remember this detail: It is not safe to access one-byte strings as
  // UTF-8 strings.
  let input = Box::new([b'h', b'e', b'l', b'l', b'o', 0xA9]);
  let s = v8::String::new_external_onebyte(scope, input).unwrap();

  assert!(s.is_external_onebyte());
  assert_eq!(s.utf8_length(scope), 7);

  let one_byte =
    unsafe { &*s.get_external_onebyte_string_resource().unwrap().as_ptr() };

  assert_eq!(one_byte.length(), 6);

  assert_eq!(one_byte.as_bytes(), [b'h', b'e', b'l', b'l', b'o', 0xA9]);
}

#[test]
fn external_onebyte_string_frees_external_memory() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  let before = isolate.get_heap_statistics().external_memory();

  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    // Allocate a large external string so the memory delta is measurable.
    let input = vec![b'x'; 1024 * 1024].into_boxed_slice();
    let _s = v8::String::new_external_onebyte(scope, input).unwrap();

    let during = scope.get_heap_statistics().external_memory();
    assert!(
      during >= before + 1024 * 1024,
      "external memory should increase after allocating external string: before={before}, during={during}",
    );
  }

  // The string is unreachable now; force GC to collect it.
  isolate.low_memory_notification();

  let after = isolate.get_heap_statistics().external_memory();
  // After GC the external memory counter should drop back down.
  // Before the fix, the destructor was *increasing* the counter instead of
  // decreasing it, so `after` would be >= `during`.
  assert!(
    after < before + 1024 * 1024,
    "external memory should decrease after GC frees external string: before={before}, after={after}",
  );
}

#[test]
fn escapable_handle_scope_from_isolate() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // Create an EscapableHandleScope nested in the current scope
  let escaped_value: v8::Local<v8::Value> = {
    let mut esc_storage = v8::EscapableHandleScope::new(scope);
    let mut pinned = unsafe { std::pin::Pin::new_unchecked(&mut esc_storage) };
    let mut esc_scope = pinned.as_mut().init();
    let value = v8::String::new(&esc_scope, "escaped!").unwrap();
    esc_scope.escape(value.into())
  };

  // The escaped value should still be valid after the scope closed
  let rust_str = escaped_value.to_rust_string_lossy(scope);
  assert_eq!(rust_str, "escaped!");
}

#[test]
fn external_twobyte_string() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  // "hello" in UTF-16
  let input: Box<[u16]> = Box::new([0x0068, 0x0065, 0x006C, 0x006C, 0x006F]);
  let s = v8::String::new_external_twobyte(scope, input).unwrap();

  assert!(s.is_external());
  assert!(s.is_external_twobyte());
  assert_eq!(s.length(), 5);
  assert_eq!(s.utf8_length(scope), 5);

  let mut buf = [0u8; 10];
  let written = s.write_utf8_v2(scope, &mut buf, v8::WriteFlags::empty(), None);
  assert_eq!(written, 5);
  assert_eq!(&buf[..5], b"hello");
}

#[test]
fn external_twobyte_string_raw() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  unsafe extern "C" fn free_u16(s: *mut u16, len: usize) {
    unsafe {
      let slice = std::slice::from_raw_parts_mut(s, len);
      drop(Box::from_raw(slice));
    }
  }

  // "hi" in UTF-16, allocated via Box then leaked for raw API
  let input: Box<[u16]> = Box::new([0x0068, 0x0069]);
  let len = input.len();
  let ptr = Box::into_raw(input) as *mut u16;

  let s =
    unsafe { v8::String::new_external_twobyte_raw(scope, ptr, len, free_u16) }
      .unwrap();

  assert!(s.is_external());
  assert!(s.is_external_twobyte());
  assert_eq!(s.length(), 2);

  let mut buf = [0u8; 10];
  let written = s.write_utf8_v2(scope, &mut buf, v8::WriteFlags::empty(), None);
  assert_eq!(written, 2);
  assert_eq!(&buf[..2], b"hi");
}

#[test]
fn bigint() {
  let _setup_guard: setup::SetupGuard<std::sync::RwLockReadGuard<'_, ()>> =
    setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let b = v8::BigInt::new_from_u64(scope, 1337);
  assert_eq!(b.u64_value(), (1337, true));

  let b = v8::BigInt::new_from_i64(scope, -1337);
  assert_eq!(b.i64_value(), (-1337, true));

  let words = vec![10, 10];
  let b = v8::BigInt::new_from_words(scope, false, &words).unwrap();
  assert_eq!(b.i64_value(), (10, false));

  let raw_b = eval(scope, "184467440737095516170n").unwrap();
  assert!(b == raw_b);

  let b = v8::BigInt::new_from_words(scope, true, &words).unwrap();
  assert_eq!(b.i64_value(), (-10, false));

  let raw_b = eval(scope, "-184467440737095516170n").unwrap();
  assert!(b == raw_b);

  let raw_b = v8::Local::<v8::BigInt>::try_from(raw_b).unwrap();

  let mut vec = vec![0; raw_b.word_count()];
  assert_eq!(raw_b.to_words_array(&mut vec), (true, &mut [10, 10][..]));

  let mut vec = vec![0; 1];
  assert_eq!(raw_b.to_words_array(&mut vec), (true, &mut [10][..]));

  let mut vec = vec![1337, 20];
  assert_eq!(raw_b.to_words_array(&mut vec), (true, &mut [10, 10][..]));
}

// SerDes testing
type ArrayBuffers = Vec<v8::SharedRef<v8::BackingStore>>;

struct Custom1Value<'a> {
  array_buffers: RefCell<&'a mut ArrayBuffers>,
}

impl<'a> Custom1Value<'a> {
  fn serializer<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    array_buffers: &'a mut ArrayBuffers,
  ) -> v8::ValueSerializer<'a> where {
    let array_buffers = RefCell::new(array_buffers);
    v8::ValueSerializer::new(scope, Box::new(Self { array_buffers }))
  }

  fn deserializer<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    data: &[u8],
    array_buffers: &'a mut ArrayBuffers,
  ) -> v8::ValueDeserializer<'a> {
    let array_buffers = RefCell::new(array_buffers);
    v8::ValueDeserializer::new(scope, Box::new(Self { array_buffers }), data)
  }
}

impl v8::ValueSerializerImpl for Custom1Value<'_> {
  #[allow(unused_variables)]
  fn throw_data_clone_error<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    message: v8::Local<'s, v8::String>,
  ) {
    let error = v8::Exception::error(scope, message);
    scope.throw_exception(error);
  }

  #[allow(unused_variables)]
  fn get_shared_array_buffer_id<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    shared_array_buffer: v8::Local<'s, v8::SharedArrayBuffer>,
  ) -> Option<u32> {
    self.array_buffers.borrow_mut().push(
      v8::SharedArrayBuffer::get_backing_store(&shared_array_buffer),
    );
    Some((self.array_buffers.borrow().len() as u32) - 1)
  }

  fn write_host_object<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    value_serializer: &dyn v8::ValueSerializerHelper,
  ) -> Option<bool> {
    let key = v8::String::new(scope, "hostObject").unwrap();
    let value = object
      .get(scope, key.into())
      .unwrap()
      .uint32_value(scope)
      .unwrap();
    value_serializer.write_uint32(value);
    Some(true)
  }
}

impl v8::ValueDeserializerImpl for Custom1Value<'_> {
  #[allow(unused_variables)]
  fn get_shared_array_buffer_from_id<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    transfer_id: u32,
  ) -> Option<v8::Local<'s, v8::SharedArrayBuffer>> {
    let backing_store = self
      .array_buffers
      .borrow()
      .get(transfer_id as usize)
      .unwrap()
      .clone();
    Some(v8::SharedArrayBuffer::with_backing_store(
      scope,
      &backing_store,
    ))
  }

  fn read_host_object<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    value_deserializer: &dyn v8::ValueDeserializerHelper,
  ) -> Option<v8::Local<'s, v8::Object>> {
    let mut value = 0;
    value_deserializer.read_uint32(&mut value);
    let template = v8::ObjectTemplate::new(scope);
    template.set_internal_field_count(1);
    let host_object = template.new_instance(scope).unwrap();
    let key = v8::String::new(scope, "readHostObject").unwrap();
    let value = v8::Integer::new_from_unsigned(scope, value);
    host_object.set(scope, key.into(), value.into());
    Some(host_object)
  }
}

#[test]
fn value_serializer_and_deserializer() {
  use v8::ValueDeserializerHelper;
  use v8::ValueSerializerHelper;

  let _setup_guard = setup::parallel_test();
  let mut array_buffers = ArrayBuffers::new();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  let buffer;
  {
    let value_serializer = Custom1Value::serializer(scope, &mut array_buffers);
    value_serializer.write_header();
    value_serializer.write_double(55.44);
    value_serializer.write_uint32(22);
    buffer = value_serializer.release();
    assert_eq!(value_serializer.release(), Vec::new());
  }

  let mut double: f64 = 0.0;
  let mut int32: u32 = 0;
  {
    let value_deserializer =
      Custom1Value::deserializer(scope, &buffer, &mut array_buffers);
    assert_eq!(value_deserializer.read_header(context), Some(true));
    assert!(value_deserializer.read_double(&mut double));
    assert!(value_deserializer.read_uint32(&mut int32));

    assert!(!value_deserializer.read_uint32(&mut int32));
  }

  assert!((double - 55.44).abs() < f64::EPSILON);
  assert_eq!(int32, 22);
}

#[test]
fn value_serializer_and_deserializer_js_objects() {
  use v8::ValueDeserializerHelper;
  use v8::ValueSerializerHelper;

  let buffer;
  let mut array_buffers = ArrayBuffers::new();
  {
    let _setup_guard = setup::parallel_test();
    let isolate = &mut v8::Isolate::new(Default::default());

    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let objects: v8::Local<v8::Value> = eval(
      scope,
      r#"[
        undefined,
        true,
        false,
        null,
        33,
        44.444,
        99999.55434344,
        "test",
        new String("test"),
        [1, 2, 3],
        {a: "tt", add: "tsqqqss"}
      ]"#,
    )
    .unwrap();
    let value_serializer = Custom1Value::serializer(scope, &mut array_buffers);
    value_serializer.write_header();
    assert_eq!(value_serializer.write_value(context, objects), Some(true));

    buffer = value_serializer.release();
  }

  {
    let _setup_guard = setup::parallel_test();
    let isolate = &mut v8::Isolate::new(Default::default());

    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let value_deserializer =
      Custom1Value::deserializer(scope, &buffer, &mut array_buffers);
    assert_eq!(value_deserializer.read_header(context), Some(true));
    let name = v8::String::new(scope, "objects").unwrap();
    let objects: v8::Local<v8::Value> =
      value_deserializer.read_value(context).unwrap();
    drop(value_deserializer);

    context.global(scope).set(scope, name.into(), objects);

    let result: v8::Local<v8::Value> = eval(
      scope,
      r#"
      {
        const compare = [
          undefined,
          true,
          false,
          null,
          33,
          44.444,
          99999.55434344,
          "test",
          new String("test"),
          [1, 2, 3],
          {a: "tt", add: "tsqqqss"}
        ];
        let equal = true;
        function obj_isEquivalent(a, b) {
          if (a == null) return b == null;
          let aProps = Object.getOwnPropertyNames(a);
          let bProps = Object.getOwnPropertyNames(b);
          if (aProps.length != bProps.length) return false;
          for (let i = 0; i < aProps.length; i++) {
            let propName = aProps[i];
            if (a[propName] !== b[propName]) return false;
          }
          return true;
        }
        function arr_isEquivalent(a, b) {
          if (a.length != b.length) return false;
          for (let i = 0; i < Math.max(a.length, b.length); i++) {
              if (a[i] !== b[i]) return false;
          }
          return true;
        }
        objects.forEach(function (item, index) {
          let other = compare[index];
          if (Array.isArray(item)) {
            equal = equal && arr_isEquivalent(item, other);
          } else if (typeof item == 'object') {
            equal = equal && obj_isEquivalent(item, other);
          } else {
            equal = equal && (item == objects[index]);
          }
        });
        equal.toString()
      }
      "#,
    )
    .unwrap();

    let expected = v8::String::new(scope, "true").unwrap();
    assert!(expected.strict_equals(result));
  }
}

#[test]
fn value_serializer_and_deserializer_array_buffers() {
  let buffer;
  let mut array_buffers = ArrayBuffers::new();
  {
    let _setup_guard = setup::parallel_test();
    let isolate = &mut v8::Isolate::new(Default::default());

    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let objects: v8::Local<v8::Value> = eval(
      scope,
      r#"{
      var sab = new SharedArrayBuffer(10);
      var arr = new Int8Array(sab);
      arr[3] = 4;
      sab
      }"#,
    )
    .unwrap();
    let value_serializer = Custom1Value::serializer(scope, &mut array_buffers);
    assert_eq!(value_serializer.write_value(context, objects), Some(true));

    buffer = value_serializer.release();
  }

  {
    let _setup_guard = setup::parallel_test();
    let isolate = &mut v8::Isolate::new(Default::default());

    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let value_deserializer =
      Custom1Value::deserializer(scope, &buffer, &mut array_buffers);
    let name = v8::String::new(scope, "objects").unwrap();
    let objects: v8::Local<v8::Value> =
      value_deserializer.read_value(context).unwrap();
    drop(value_deserializer);

    context.global(scope).set(scope, name.into(), objects);

    let result: v8::Local<v8::Value> = eval(
      scope,
      r#"
      {
        var arr = new Int8Array(objects);
        arr.toString()
      }
      "#,
    )
    .unwrap();

    let expected = v8::String::new(scope, "0,0,0,4,0,0,0,0,0,0").unwrap();
    assert!(expected.strict_equals(result));
  }
}

#[test]
fn value_serializer_and_deserializer_embedder_host_object() {
  let buffer;
  let expected: u32 = 123;
  let mut array_buffers = ArrayBuffers::new();
  {
    let _setup_guard = setup::parallel_test();
    let isolate = &mut v8::Isolate::new(Default::default());

    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let template = v8::ObjectTemplate::new(scope);
    template.set_internal_field_count(1);
    let host_object = template.new_instance(scope).unwrap();
    let key = v8::String::new(scope, "hostObject").unwrap();
    let value = v8::Integer::new_from_unsigned(scope, expected);
    host_object.set(scope, key.into(), value.into());

    let value_serializer = Custom1Value::serializer(scope, &mut array_buffers);
    assert_eq!(
      value_serializer.write_value(context, host_object.into()),
      Some(true)
    );

    buffer = value_serializer.release();
  }

  {
    let _setup_guard = setup::parallel_test();
    let isolate = &mut v8::Isolate::new(Default::default());

    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let value_deserializer =
      Custom1Value::deserializer(scope, &buffer, &mut array_buffers);
    let host_object_out = value_deserializer
      .read_value(context)
      .unwrap()
      .to_object(scope)
      .unwrap();
    drop(value_deserializer);
    let key = v8::String::new(scope, "readHostObject").unwrap();
    let value = host_object_out
      .get(scope, key.into())
      .unwrap()
      .uint32_value(scope)
      .unwrap();
    assert_eq!(value, expected);
  }
}

struct Custom2Value {}

impl Custom2Value {
  fn serializer<'i>(
    scope: &mut v8::PinScope<'_, 'i>,
  ) -> v8::ValueSerializer<'i> {
    v8::ValueSerializer::new(scope, Box::new(Self {}))
  }
}

impl v8::ValueSerializerImpl for Custom2Value {
  #[allow(unused_variables)]
  fn throw_data_clone_error<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    message: v8::Local<'s, v8::String>,
  ) {
    v8::tc_scope!(let scope, scope);

    let error = v8::Exception::error(scope, message);
    scope.throw_exception(error);
  }
}

#[test]
fn value_serializer_not_implemented() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  v8::tc_scope!(let scope, scope);

  let objects: v8::Local<v8::Value> = eval(
    scope,
    r#"{
    var sab = new SharedArrayBuffer(10);
    var arr = new Int8Array(sab);
    arr[3] = 4;
    sab
    }"#,
  )
  .unwrap();
  let value_serializer = Custom2Value::serializer(scope);
  assert_eq!(value_serializer.write_value(context, objects), None);

  assert!(scope.exception().is_some());
  assert!(scope.stack_trace().is_some());
  assert!(scope.message().is_some());
  assert_eq!(
    scope
      .message()
      .unwrap()
      .get(scope)
      .to_rust_string_lossy(scope),
    "Uncaught Error: #<SharedArrayBuffer> could not be cloned."
  );
}

struct Custom3Value {}

impl Custom3Value {
  fn serializer<'i>(
    scope: &mut v8::PinScope<'_, 'i>,
  ) -> v8::ValueSerializer<'i> {
    v8::ValueSerializer::new(scope, Box::new(Self {}))
  }

  fn deserializer<'i>(
    scope: &mut v8::PinScope<'_, 'i>,
    data: &[u8],
  ) -> v8::ValueDeserializer<'i> {
    v8::ValueDeserializer::new(scope, Box::new(Self {}), data)
  }
}

impl v8::ValueSerializerImpl for Custom3Value {
  #[allow(unused_variables)]
  fn throw_data_clone_error<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    message: v8::Local<'s, v8::String>,
  ) {
    let error = v8::Exception::error(scope, message);
    scope.throw_exception(error);
  }

  fn has_custom_host_object(&self, _isolate: &v8::Isolate) -> bool {
    true
  }

  fn is_host_object<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
  ) -> Option<bool> {
    let key = v8::String::new(scope, "hostObject").unwrap();
    object.has_own_property(scope, key.into())
  }

  fn write_host_object<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    value_serializer: &dyn v8::ValueSerializerHelper,
  ) -> Option<bool> {
    let key = v8::String::new(scope, "hostObject").unwrap();
    let value = object
      .get(scope, key.into())
      .unwrap()
      .uint32_value(scope)
      .unwrap();
    value_serializer.write_uint32(value);
    Some(true)
  }
}

impl v8::ValueDeserializerImpl for Custom3Value {
  fn read_host_object<'s>(
    &self,
    scope: &mut v8::PinScope<'s, '_>,
    value_deserializer: &dyn v8::ValueDeserializerHelper,
  ) -> Option<v8::Local<'s, v8::Object>> {
    let mut value = 0;
    value_deserializer.read_uint32(&mut value);
    let host_object = v8::Object::new(scope);
    let key = v8::String::new(scope, "readHostObject").unwrap();
    let value = v8::Integer::new_from_unsigned(scope, value);
    host_object.set(scope, key.into(), value.into());
    Some(host_object)
  }
}

#[test]
fn value_serializer_and_deserializer_custom_host_object() {
  let buffer;
  let expected: u32 = 123;
  {
    let _setup_guard = setup::parallel_test();
    let isolate = &mut v8::Isolate::new(Default::default());

    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let host_object = v8::Object::new(scope);
    let key = v8::String::new(scope, "hostObject").unwrap();
    let value = v8::Integer::new_from_unsigned(scope, expected);
    host_object.set(scope, key.into(), value.into());

    let value_serializer = Custom3Value::serializer(scope);
    assert_eq!(
      value_serializer.write_value(context, host_object.into()),
      Some(true)
    );

    buffer = value_serializer.release();
  }

  {
    let _setup_guard = setup::parallel_test();
    let isolate = &mut v8::Isolate::new(Default::default());

    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let value_deserializer = Custom3Value::deserializer(scope, &buffer);
    let host_object_out = value_deserializer
      .read_value(context)
      .unwrap()
      .to_object(scope)
      .unwrap();
    drop(value_deserializer);
    let key = v8::String::new(scope, "readHostObject").unwrap();
    let has_prop = host_object_out.has_own_property(scope, key.into()).unwrap();
    assert!(has_prop);
    let value = host_object_out
      .get(scope, key.into())
      .unwrap()
      .uint32_value(scope)
      .unwrap();
    assert_eq!(value, expected);
  }
}

#[test]
fn memory_pressure_notification() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  isolate.memory_pressure_notification(v8::MemoryPressureLevel::Moderate);
  isolate.memory_pressure_notification(v8::MemoryPressureLevel::Critical);
  isolate.memory_pressure_notification(v8::MemoryPressureLevel::None);
}

#[test]
fn clear_kept_objects() {
  // This test is flaky when run in parallel because it might end up triggering a GC on
  // some other test's data
  let _setup_guard = setup::sequential_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let step1 = r#"
    var weakrefs = [];
    for (let i = 0; i < 424242; i++) weakrefs.push(new WeakRef({ i }));
  "#;
  let step2 = r#"
    if (weakrefs.some(w => !w.deref())) throw "fail";
  "#;

  let step3 = r#"
    if (weakrefs.every(w => w.deref())) throw "fail";
  "#;

  eval(scope, step1).unwrap();
  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  eval(scope, step2).unwrap();
  scope.clear_kept_objects();
  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  eval(scope, step3).unwrap();
}

#[test]
fn wasm_streaming_callback() {
  thread_local! {
    static WS: RefCell<Option<v8::WasmStreaming<false>>> = const { RefCell::new(None) };
  }

  let callback = |scope: &mut v8::PinScope,
                  url: v8::Local<v8::Value>,
                  ws: v8::WasmStreaming<false>| {
    assert_eq!("https://example.com", url.to_rust_string_lossy(scope));
    WS.with(|slot| assert!(slot.borrow_mut().replace(ws).is_none()));
  };

  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(v8::CreateParams::default());
  isolate.set_wasm_streaming_callback(callback);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let script = r#"
    globalThis.result = null;
    WebAssembly
      .compileStreaming("https://example.com")
      .then(result => globalThis.result = result);
  "#;
  eval(scope, script).unwrap();
  assert!(scope.has_pending_background_tasks());

  let global = context.global(scope);
  let name = v8::String::new(scope, "result").unwrap().into();
  assert!(global.get(scope, name).unwrap().is_null());

  let mut ws = WS.with(|slot| slot.borrow_mut().take().unwrap());
  assert!(global.get(scope, name).unwrap().is_null());

  // MVP of WASM modules: contains only the magic marker and the version (1).
  ws.on_bytes_received(&[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
  assert!(global.get(scope, name).unwrap().is_null());

  ws.set_url("https://example2.com");
  assert!(global.get(scope, name).unwrap().is_null());

  ws.finish();
  assert!(!scope.has_pending_background_tasks());

  let result = global.get(scope, name).unwrap();
  assert!(result.is_wasm_module_object());

  let wasm_module_object: v8::Local<v8::WasmModuleObject> =
    result.try_into().unwrap();
  let compiled_wasm_module = wasm_module_object.get_compiled_module();
  assert_eq!(compiled_wasm_module.source_url(), "https://example2.com");

  let script = r#"
    globalThis.result = null;
    WebAssembly
      .compileStreaming("https://example.com")
      .catch(result => globalThis.result = result);
  "#;
  eval(scope, script).unwrap();

  let ws = WS.with(|slot| slot.borrow_mut().take().unwrap());
  assert!(global.get(scope, name).unwrap().is_null());

  let exception = v8::Object::new(scope).into(); // Can be anything.
  ws.abort(Some(exception));
  // We did not set wasm resolve callback so V8 uses the default one that
  // runs microtasks automatically.
  while v8::Platform::pump_message_loop(
    &v8::V8::get_current_platform(),
    scope,
    false, // don't block if there are no tasks
  ) {}
  assert!(global.get(scope, name).unwrap().strict_equals(exception));
}

#[test]
fn wasm_module_compilation() {
  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(v8::CreateParams::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // Start compilation.
  let mut compilation = v8::WasmModuleCompilation::new();

  // MVP of WASM modules: magic marker + version 1.
  compilation
    .on_bytes_received(&[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);

  compilation.set_url("https://example.com/test.wasm");

  // Finish compilation.
  let result: Rc<RefCell<Option<v8::Global<v8::WasmModuleObject>>>> =
    Rc::new(RefCell::new(None));
  let result_clone = result.clone();
  compilation.finish(scope, None, move |isolate, r| match r {
    Ok(module) => {
      result_clone
        .borrow_mut()
        .replace(v8::Global::new(isolate, module));
    }
    Err(_) => panic!("wasm compilation failed"),
  });

  // Execute pending tasks.
  while v8::Platform::pump_message_loop(
    &v8::V8::get_current_platform(),
    scope,
    false,
  ) {}

  let global_module = result.borrow_mut().take();
  assert!(global_module.is_some());
}

#[test]
fn wasm_module_compilation_abort() {
  let _setup_guard = setup::parallel_test();

  // Start compilation and abort it.
  let mut compilation = v8::WasmModuleCompilation::new();
  compilation
    .on_bytes_received(&[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
  compilation.abort();
}

#[test]
fn script_id() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  let source = v8::String::new(scope, "1 + 2").unwrap();
  let script = v8::Script::compile(scope, source, None).unwrap();

  let script_id = script.script_id();
  assert!(script_id > 0);
  assert_eq!(script.get_unbound_script(scope).script_id(), script_id);
}

#[test]
fn unbound_script_conversion() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let unbound_script = {
    let esc = pin!(v8::EscapableHandleScope::new(scope));
    let mut esc = esc.init();
    let source = v8::String::new(
      &esc,
      "'Hello ' + value\n//# sourceMappingURL=foo.js.map",
    )
    .unwrap();
    let script = v8::Script::compile(&esc, source, None).unwrap();
    esc.escape(script.get_unbound_script(&esc))
  };

  {
    // Execute the script in another context.
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let global_object = scope.get_current_context().global(scope);
    let key = v8::String::new(scope, "value").unwrap();
    let value = v8::String::new(scope, "world").unwrap();
    global_object.set(scope, key.into(), value.into());

    let script = unbound_script.bind_to_current_context(scope);
    let result = script.run(scope).unwrap();
    assert_eq!(result.to_rust_string_lossy(scope), "Hello world");
  }
}

#[test]
fn get_source_mapping_from_comment() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // TODO(bartlomieju): add a shorter version of `v8::ScriptOrigin`
  let resource_name =
    v8::String::new(scope, "http://www.foo.com/foo.js").unwrap();
  let resource_line_offset = 0;
  let resource_column_offset = 0;
  let resource_is_shared_cross_origin = false;
  let script_id = -1;
  let resource_is_opaque = false;
  let is_wasm = false;
  let is_module = false;

  let script_origin = v8::ScriptOrigin::new(
    scope,
    resource_name.into(),
    resource_line_offset,
    resource_column_offset,
    resource_is_shared_cross_origin,
    script_id,
    None,
    resource_is_opaque,
    is_wasm,
    is_module,
    None,
  );
  let code =
    v8::String::new(scope, "var foo;\n//# sourceMappingURL=foo.js.map")
      .unwrap();
  let mut source = v8::script_compiler::Source::new(code, Some(&script_origin));
  let script = v8::script_compiler::compile(
    scope,
    &mut source,
    v8::script_compiler::CompileOptions::EagerCompile,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();
  let source_mapping_url = script
    .get_unbound_script(scope)
    .get_source_mapping_url(scope)
    .to_rust_string_lossy(scope);
  assert_eq!("foo.js.map", source_mapping_url);
}

#[test]
fn origin_source_map_overrides_source_mapping_url_comment() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let expected_source_map_url = "http://override/foo.js.map";
  // TODO(bartlomieju): add a shorter version of `v8::ScriptOrigin`
  let resource_name =
    v8::String::new(scope, "http://www.foo.com/foo.js").unwrap();
  let resource_line_offset = 13;
  let resource_column_offset = 0;
  let resource_is_shared_cross_origin = false;
  let script_id = -1;
  let source_map_url = v8::String::new(scope, expected_source_map_url).unwrap();
  let resource_is_opaque = false;
  let is_wasm = false;
  let is_module = false;

  let script_origin = v8::ScriptOrigin::new(
    scope,
    resource_name.into(),
    resource_line_offset,
    resource_column_offset,
    resource_is_shared_cross_origin,
    script_id,
    Some(source_map_url.into()),
    resource_is_opaque,
    is_wasm,
    is_module,
    None,
  );
  let code =
    v8::String::new(scope, "var foo;\n//# sourceMappingURL=foo.js.map")
      .unwrap();
  let mut source = v8::script_compiler::Source::new(code, Some(&script_origin));
  let script = v8::script_compiler::compile(
    scope,
    &mut source,
    v8::script_compiler::CompileOptions::EagerCompile,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();
  let source_mapping_url = script
    .get_unbound_script(scope)
    .get_source_mapping_url(scope)
    .to_rust_string_lossy(scope);
  assert_eq!(expected_source_map_url, source_mapping_url);
}

#[test]
fn ignore_origin_source_map_empty_string() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // TODO(bartlomieju): add a shorter version of `v8::ScriptOrigin`
  let resource_name =
    v8::String::new(scope, "http://www.foo.com/foo.js").unwrap();
  let resource_line_offset = 0;
  let resource_column_offset = 0;
  let resource_is_shared_cross_origin = false;
  let script_id = -1;
  let source_map_url = v8::String::new(scope, "").unwrap();
  let resource_is_opaque = false;
  let is_wasm = false;
  let is_module = false;

  let script_origin = v8::ScriptOrigin::new(
    scope,
    resource_name.into(),
    resource_line_offset,
    resource_column_offset,
    resource_is_shared_cross_origin,
    script_id,
    Some(source_map_url.into()),
    resource_is_opaque,
    is_wasm,
    is_module,
    None,
  );
  let code =
    v8::String::new(scope, "var foo;\n//# sourceMappingURL=foo.js.map")
      .unwrap();
  let mut source = v8::script_compiler::Source::new(code, Some(&script_origin));
  let script = v8::script_compiler::compile(
    scope,
    &mut source,
    v8::script_compiler::CompileOptions::EagerCompile,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();
  let source_mapping_url = script
    .get_unbound_script(scope)
    .get_source_mapping_url(scope)
    .to_rust_string_lossy(scope);
  assert_eq!("foo.js.map", source_mapping_url);
}

#[test]
fn no_source_map_comment() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // TODO(bartlomieju): add a shorter version of `v8::ScriptOrigin`
  let resource_name =
    v8::String::new(scope, "http://www.foo.com/foo.js").unwrap();
  let resource_line_offset = 0;
  let resource_column_offset = 0;
  let resource_is_shared_cross_origin = false;
  let script_id = -1;
  let source_map_url = v8::undefined(scope);
  let resource_is_opaque = false;
  let is_wasm = false;
  let is_module = false;

  let script_origin = v8::ScriptOrigin::new(
    scope,
    resource_name.into(),
    resource_line_offset,
    resource_column_offset,
    resource_is_shared_cross_origin,
    script_id,
    Some(source_map_url.into()),
    resource_is_opaque,
    is_wasm,
    is_module,
    None,
  );
  let code = v8::String::new(scope, "var foo;\n").unwrap();
  let mut source = v8::script_compiler::Source::new(code, Some(&script_origin));
  let script = v8::script_compiler::compile(
    scope,
    &mut source,
    v8::script_compiler::CompileOptions::EagerCompile,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();
  let source_mapping_url = script
    .get_unbound_script(scope)
    .get_source_mapping_url(scope)
    .to_rust_string_lossy(scope);
  assert_eq!("undefined", source_mapping_url);
}

#[test]
fn ept_torture_test() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  // This should not OOM or crash when we run in a tight loop as the EPT should be subject
  // to GC.
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = v8::String::new(
      scope,
      r#"
        for(let i = 0; i < 100_000; i++) new ArrayBuffer(1024 * 1024);
        "OK";
      "#,
    )
    .unwrap();
    let script = v8::Script::compile(scope, source, None).unwrap();
    let result = script.run(scope).unwrap();
    assert_eq!(result.to_rust_string_lossy(scope), "OK");
  }
}

#[test]
// We cannot run this test if sandboxing is enabled as rust_allocator
// cannot be used with v8 sandbox.
#[cfg(not(feature = "v8_enable_sandbox"))]
fn run_with_rust_allocator() {
  use std::sync::Arc;

  unsafe extern "C" fn allocate(count: &AtomicUsize, n: usize) -> *mut c_void {
    count.fetch_add(n, Ordering::SeqCst);
    Box::into_raw(vec![0u8; n].into_boxed_slice()) as *mut c_void
  }
  unsafe extern "C" fn allocate_uninitialized(
    count: &AtomicUsize,
    n: usize,
  ) -> *mut c_void {
    count.fetch_add(n, Ordering::SeqCst);
    let mut store: Vec<MaybeUninit<u8>> = Vec::with_capacity(n);
    unsafe { store.set_len(n) };
    Box::into_raw(store.into_boxed_slice()) as *mut [u8] as *mut c_void
  }
  unsafe extern "C" fn free(count: &AtomicUsize, data: *mut c_void, n: usize) {
    count.fetch_sub(n, Ordering::SeqCst);
    let _ = unsafe {
      Box::from_raw(std::ptr::slice_from_raw_parts_mut(data as *mut u8, n))
    };
  }
  unsafe extern "C" fn drop(count: *const AtomicUsize) {
    unsafe { Arc::from_raw(count) };
  }

  let vtable: &'static v8::RustAllocatorVtable<AtomicUsize> =
    &v8::RustAllocatorVtable {
      allocate,
      allocate_uninitialized,
      free,
      drop,
      max_allocation_size: None,
    };
  let count = Arc::new(AtomicUsize::new(0));

  let _setup_guard = setup::parallel_test();
  let create_params = v8::CreateParams::default();
  assert!(!create_params.has_set_array_buffer_allocator());
  let create_params = create_params.array_buffer_allocator(unsafe {
    v8::new_rust_allocator(Arc::into_raw(count.clone()), vtable)
  });
  assert!(create_params.has_set_array_buffer_allocator());
  let isolate = &mut v8::Isolate::new(create_params);

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = v8::String::new(
      scope,
      r#"
        for(let i = 0; i < 10; i++) new ArrayBuffer(1024 * i);
        "OK";
      "#,
    )
    .unwrap();
    let script = v8::Script::compile(scope, source, None).unwrap();
    let result = script.run(scope).unwrap();
    assert_eq!(result.to_rust_string_lossy(scope), "OK");
  }
  let stats = isolate.get_heap_statistics();
  let count_loaded = count.load(Ordering::SeqCst);
  assert!(count_loaded > 0);
  assert!(count_loaded <= stats.external_memory());

  // Force a GC.
  isolate.low_memory_notification();
  let count_loaded = count.load(Ordering::SeqCst);
  assert_eq!(count_loaded, 0);

  // This should not OOM or crash when we run in a tight loop as the EPT should be subject
  // to GC.
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = v8::String::new(
      scope,
      r#"
        for(let i = 0; i < 10_000; i++) new ArrayBuffer(10 * 1024 * 1024);
        "OK";
      "#,
    )
    .unwrap();
    let script = v8::Script::compile(scope, source, None).unwrap();
    let result = script.run(scope).unwrap();
    assert_eq!(result.to_rust_string_lossy(scope), "OK");
  }
}

#[test]
#[cfg(not(feature = "v8_enable_sandbox"))]
fn run_with_rust_allocator_max_allocation_size() {
  use std::ffi::c_void;
  use std::mem::MaybeUninit;
  use std::sync::Arc;

  const LIMIT: usize = 32 * 1024;

  // The allocation functions deliberately do not enforce the limit, so every
  // rejection below must come from `max_allocation_size`.
  unsafe extern "C" fn allocate(_limit: &usize, n: usize) -> *mut c_void {
    let store = vec![0u8; n].into_boxed_slice();
    Box::into_raw(store) as *mut c_void
  }
  unsafe extern "C" fn allocate_uninitialized(
    _limit: &usize,
    n: usize,
  ) -> *mut c_void {
    let mut store: Vec<MaybeUninit<u8>> = Vec::with_capacity(n);
    unsafe { store.set_len(n) };
    Box::into_raw(store.into_boxed_slice()) as *mut [u8] as *mut c_void
  }
  unsafe extern "C" fn free(_limit: &usize, data: *mut c_void, n: usize) {
    let _ = unsafe {
      Box::from_raw(std::ptr::slice_from_raw_parts_mut(data as *mut u8, n))
    };
  }
  unsafe extern "C" fn drop(limit: *const usize) {
    unsafe { Arc::from_raw(limit) };
  }
  unsafe extern "C" fn max_allocation_size(limit: &usize) -> usize {
    *limit
  }

  let vtable: &'static v8::RustAllocatorVtable<usize> =
    &v8::RustAllocatorVtable {
      allocate,
      allocate_uninitialized,
      free,
      drop,
      max_allocation_size: Some(max_allocation_size),
    };
  let limit = Arc::new(LIMIT);

  let _setup_guard = setup::parallel_test();
  let create_params =
    v8::CreateParams::default().array_buffer_allocator(unsafe {
      v8::new_rust_allocator(Arc::into_raw(limit), vtable)
    });
  let isolate = &mut v8::Isolate::new(create_params);

  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  assert!(v8::ArrayBuffer::maybe_new(scope, LIMIT).is_some());
  assert!(v8::ArrayBuffer::maybe_new(scope, LIMIT + 1).is_none());

  let source = v8::String::new(
    scope,
    r#"
      const LIMIT = 32 * 1024;
      new ArrayBuffer(LIMIT);
      const rab = new ArrayBuffer(LIMIT / 2, { maxByteLength: LIMIT });
      rab.resize(LIMIT);
      let fixedRejected = false;
      try { new ArrayBuffer(LIMIT + 1); } catch (e) { fixedRejected = e instanceof RangeError; }
      let resizableRejected = false;
      try { new ArrayBuffer(0, { maxByteLength: LIMIT + 1 }); } catch (e) { resizableRejected = e instanceof RangeError; }
      fixedRejected && resizableRejected ? "OK" : "FAIL";
    "#,
  )
  .unwrap();
  let script = v8::Script::compile(scope, source, None).unwrap();
  let result = script.run(scope).unwrap();
  assert_eq!(result.to_rust_string_lossy(scope), "OK");
}

// Same as heap_limits()
#[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
#[test]
fn oom_callback() {
  extern "C" fn oom_handler(
    _: *const std::os::raw::c_char,
    _: &v8::OomDetails,
  ) {
    unreachable!()
  }

  let _setup_guard = setup::parallel_test();
  let params = v8::CreateParams::default().heap_limits(0, 1048576 * 8);
  let isolate = &mut v8::Isolate::new(params);
  isolate.set_oom_error_handler(oom_handler);

  // Don't attempt to trigger the OOM callback since we don't have a safe way to
  // recover from it.
}

#[test]
fn prepare_stack_trace_callback() {
  thread_local! {
    static SITES: RefCell<Option<v8::Global<v8::Array>>> = const { RefCell::new(None) };
  }

  let script = r#"
    function g() { throw new Error("boom") }
    function f() { g() }
    try {
      f()
    } catch (e) {
      e.stack
    }
  "#;

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  isolate.set_prepare_stack_trace_callback(callback);

  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  v8::tc_scope!(let scope, scope);

  let result = eval(scope, script).unwrap();
  assert_eq!(Some(42), result.uint32_value(scope));

  let sites = SITES.with(|slot| slot.borrow_mut().take()).unwrap();
  let sites = v8::Local::new(scope, sites);
  assert_eq!(3, sites.length());

  let scripts = [
    r#"
      if ("g" !== site.getFunctionName()) throw "fail";
      if (2 !== site.getLineNumber()) throw "fail";
    "#,
    r#"
      if ("f" !== site.getFunctionName()) throw "fail";
      if (3 !== site.getLineNumber()) throw "fail";
    "#,
    r#"
      if (null !== site.getFunctionName()) throw "fail";
      if (5 !== site.getLineNumber()) throw "fail";
    "#,
  ];

  let global = context.global(scope);
  let name = v8::String::new(scope, "site").unwrap().into();

  for i in 0..3 {
    let site = sites.get_index(scope, i).unwrap();
    global.set(scope, name, site).unwrap();
    let script = scripts[i as usize];
    let result = eval(scope, script);
    assert!(result.is_some());
  }

  fn callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    error: v8::Local<v8::Value>,
    sites: v8::Local<v8::Array>,
  ) -> v8::Local<'s, v8::Value> {
    let message = v8::Exception::create_message(scope, error);
    let actual = message.get(scope).to_rust_string_lossy(scope);
    assert_eq!(actual, "Uncaught Error: boom");

    SITES.with(|slot| {
      let mut slot = slot.borrow_mut();
      assert!(slot.is_none());
      *slot = Some(v8::Global::new(scope, sites));
    });

    v8::Integer::new(scope, 42).into()
  }
}

#[test]
fn icu_date() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = r#"
      (new Date(Date.UTC(2020, 5, 26, 7, 0, 0))).toLocaleString("de-DE", {
        weekday: "long",
        year: "numeric",
        month: "long",
        day: "numeric",
      });
    "#;
    let value = eval(scope, source).unwrap();
    let date_de_val = v8::String::new(scope, "Freitag, 26. Juni 2020").unwrap();
    assert!(value.is_string());
    assert!(value.strict_equals(date_de_val.into()));
  }
}

#[test]
fn icu_set_common_data_fail() {
  assert!(
    v8::icu::set_common_data_78(&[1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0]).is_err()
  );
}

#[test]
fn icu_default_time_zone() {
  // Mutates the process-wide ICU default time zone, which also affects how
  // other tests' `Date`s render, so take the exclusive lock.
  let _setup_guard = setup::sequential_test();

  // Restore the original default when the test ends, including on panic, so a
  // failure here doesn't cascade into every test that renders a `Date`.
  struct RestoreTimeZone(String);
  impl Drop for RestoreTimeZone {
    fn drop(&mut self) {
      // The host zone may be undetectable ("Etc/Unknown"), which isn't
      // settable; fall back to UTC rather than leaving the zone we installed.
      // Deliberately no assert here: this can run while unwinding.
      if !v8::icu::set_default_time_zone(&self.0) {
        let _ = v8::icu::set_default_time_zone("UTC");
      }
    }
  }
  let _restore = RestoreTimeZone(v8::icu::get_default_time_zone());

  // Unknown ids are rejected and leave the current default alone.
  let before = v8::icu::get_default_time_zone();
  assert!(!v8::icu::set_default_time_zone("Not/AZone"));
  assert!(!v8::icu::set_default_time_zone("America/New\0_York"));
  assert_eq!(v8::icu::get_default_time_zone(), before);

  assert!(v8::icu::set_default_time_zone("UTC"));
  assert_eq!(v8::icu::get_default_time_zone(), "UTC");

  assert!(v8::icu::set_default_time_zone("America/New_York"));
  assert_eq!(v8::icu::get_default_time_zone(), "America/New_York");

  let isolate = &mut v8::Isolate::new(Default::default());
  isolate
    .date_time_configuration_change_notification(v8::TimeZoneDetection::Skip);
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    // 2020-06-26T07:00:00Z is 03:00 in America/New_York (EDT, UTC-4).
    let source = r#"
      new Date(Date.UTC(2020, 5, 26, 7, 0, 0)).getHours();
    "#;
    let value = eval(scope, source).unwrap();
    assert_eq!(value.number_value(scope).unwrap(), 3.0);
  }
}

#[test]
fn icu_format() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = r#"
      new Intl.NumberFormat("ja-JP", { style: "currency", currency: "JPY" }).format(
        1230000,
      );
    "#;
    let value = eval(scope, source).unwrap();
    let currency_jpy_val = v8::String::new(scope, "￥1,230,000").unwrap();
    assert!(value.is_string());
    assert!(value.strict_equals(currency_jpy_val.into()));
  }
}

#[test]
fn icu_collator() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  let source = v8::String::new(scope, "new Intl.Collator('en-US')").unwrap();
  let script = v8::Script::compile(scope, source, None).unwrap();
  assert!(script.run(scope).is_some());
}

fn create_module<'s>(
  scope: &mut v8::PinScope<'s, '_, v8::Context>,
  source: &str,
  code_cache: Option<v8::UniqueRef<v8::CachedData>>,
  options: v8::script_compiler::CompileOptions,
) -> v8::Local<'s, v8::Module> {
  let source = v8::String::new(scope, source).unwrap();
  let resource_name = v8::String::new(scope, "<resource>").unwrap();
  let script_origin = v8::ScriptOrigin::new(
    scope,
    resource_name.into(),
    0,
    0,
    false,
    0,
    None,
    false,
    false,
    true,
    None,
  );
  let has_cache = code_cache.is_some();
  let mut source = match code_cache {
    Some(x) => v8::script_compiler::Source::new_with_cached_data(
      source,
      Some(&script_origin),
      x,
    ),
    None => v8::script_compiler::Source::new(source, Some(&script_origin)),
  };
  let module = v8::script_compiler::compile_module2(
    scope,
    &mut source,
    options,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();
  let code_cache = source.get_cached_data();
  assert_eq!(code_cache.is_some(), has_cache);
  if let Some(code_cache) = code_cache {
    assert!(!code_cache.rejected());
  }
  module
}

fn create_unbound_module_script<'s>(
  scope: &mut v8::PinScope<'s, '_, v8::Context>,
  source: &str,
  code_cache: Option<v8::UniqueRef<v8::CachedData>>,
) -> v8::Local<'s, v8::UnboundModuleScript> {
  let module = create_module(
    scope,
    source,
    code_cache,
    v8::script_compiler::CompileOptions::NoCompileOptions,
  );
  module.get_unbound_module_script(scope)
}

#[test]
fn unbound_module_script_conversion() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let mut scope = v8::ContextScope::new(scope, context);
  create_unbound_module_script(&mut scope, "'Hello ' + value", None);
}

#[test]
fn cached_data_version_tag() {
  let _setup_guard = setup::sequential_test();
  // The value is unpredictable/unstable, as it is generated from a combined
  // hash of the V8 version number and select configuration flags. This test
  // asserts that it returns the same value twice in a row (the value ought to
  // be stable for a given v8 build), which also verifies the binding does not
  // result in a crash.
  assert_eq!(
    v8::script_compiler::cached_data_version_tag(),
    v8::script_compiler::cached_data_version_tag()
  );
}

#[test]
fn code_cache() {
  fn resolve_callback<'s>(
    _context: v8::Local<'s, v8::Context>,
    _specifier: v8::Local<'s, v8::String>,
    _import_attributes: v8::Local<'s, v8::FixedArray>,
    _referrer: v8::Local<'s, v8::Module>,
  ) -> Option<v8::Local<'s, v8::Module>> {
    None
  }

  const CODE: &str = "export const hello = 'world';";
  let _setup_guard = setup::parallel_test();

  let code_cache = {
    let isolate = &mut v8::Isolate::new(Default::default());
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let mut scope = v8::ContextScope::new(scope, context);
    let unbound_module_script =
      create_unbound_module_script(&mut scope, CODE, None);
    unbound_module_script.create_code_cache().unwrap().to_vec()
  };

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let mut scope = v8::ContextScope::new(scope, context);
  let module = create_module(
    &mut scope,
    CODE,
    Some(v8::CachedData::new(&code_cache)),
    v8::script_compiler::CompileOptions::ConsumeCodeCache,
  );
  let scope = pin!(v8::HandleScope::new(&mut scope));
  let scope = scope.init();
  module.instantiate_module(&scope, resolve_callback).unwrap();
  module.evaluate(&scope).unwrap();
  let top =
    v8::Local::<v8::Object>::try_from(module.get_module_namespace()).unwrap();

  let key = v8::String::new(&scope, "hello").unwrap();
  let value =
    v8::Local::<v8::String>::try_from(top.get(&scope, key.into()).unwrap())
      .unwrap();
  assert_eq!(&value.to_rust_string_lossy(&scope), "world");
}

#[test]
fn function_code_cache() {
  const CODE: &str = "return word.split('').reverse().join('');";
  let _setup_guard = setup::parallel_test();

  let code_cache = {
    let isolate = &mut v8::Isolate::new(Default::default());
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    let mut source = v8::script_compiler::Source::new(
      v8::String::new(scope, CODE).unwrap(),
      None,
    );
    let word = v8::String::new(scope, "word").unwrap();
    let function = v8::script_compiler::compile_function(
      scope,
      &mut source,
      &[word],
      &[],
      v8::script_compiler::CompileOptions::EagerCompile,
      v8::script_compiler::NoCacheReason::NoReason,
    )
    .unwrap();
    function.create_code_cache().unwrap()
  };

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let mut source = v8::script_compiler::Source::new_with_cached_data(
    v8::String::new(scope, CODE).unwrap(),
    None,
    code_cache,
  );
  let word = v8::String::new(scope, "word").unwrap();
  let function = v8::script_compiler::compile_function(
    scope,
    &mut source,
    &[word],
    &[],
    v8::script_compiler::CompileOptions::EagerCompile,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();

  let input = v8::String::new(scope, "input").unwrap().into();
  let expected = v8::String::new(scope, "tupni").unwrap();
  let undefined = v8::undefined(scope).into();
  assert_eq!(expected, function.call(scope, undefined, &[input]).unwrap());
}

#[test]
fn eager_compile_script() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let code = v8::String::new(scope, "1 + 1").unwrap();
  let mut source = v8::script_compiler::Source::new(code, None);
  let script = v8::script_compiler::compile(
    scope,
    &mut source,
    v8::script_compiler::CompileOptions::EagerCompile,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();
  let ret = script.run(scope).unwrap();
  assert_eq!(ret.uint32_value(scope).unwrap(), 2);
}

#[test]
fn code_cache_script() {
  const CODE: &str = "1 + 1";
  let _setup_guard = setup::parallel_test();
  let code_cache = {
    let isolate = &mut v8::Isolate::new(Default::default());
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let code = v8::String::new(scope, CODE).unwrap();
    let mut source = v8::script_compiler::Source::new(code, None);
    let script = v8::script_compiler::compile_unbound_script(
      scope,
      &mut source,
      v8::script_compiler::CompileOptions::EagerCompile,
      v8::script_compiler::NoCacheReason::NoReason,
    )
    .unwrap();
    script.create_code_cache().unwrap().to_vec()
  };

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let code = v8::String::new(scope, CODE).unwrap();
  let mut source = v8::script_compiler::Source::new_with_cached_data(
    code,
    None,
    v8::CachedData::new(&code_cache),
  );
  let script = v8::script_compiler::compile(
    scope,
    &mut source,
    v8::script_compiler::CompileOptions::ConsumeCodeCache,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();
  let code_cache = source.get_cached_data();
  assert!(code_cache.is_some());
  assert!(!code_cache.unwrap().rejected());
  let ret = script.run(scope).unwrap();
  assert_eq!(ret.uint32_value(scope).unwrap(), 2);
}

#[test]
fn compile_function() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let x = v8::Integer::new(scope, 42);
  let y = v8::Integer::new(scope, 1337);

  let argument = v8::String::new(scope, "x").unwrap();
  let extension = v8::Object::new(scope);
  let name = v8::String::new(scope, "y").unwrap();
  extension.set(scope, name.into(), y.into()).unwrap();

  let source = v8::String::new(scope, "return x * y").unwrap();
  let mut source = v8::script_compiler::Source::new(source, None);
  let function = v8::script_compiler::compile_function(
    scope,
    &mut source,
    &[argument],
    &[extension],
    v8::script_compiler::CompileOptions::NoCompileOptions,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();

  let undefined = v8::undefined(scope).into();
  let result = function.call(scope, undefined, &[x.into()]).unwrap();
  assert!(result.is_int32());
  assert_eq!(42 * 1337, result.int32_value(scope).unwrap());
}

static EXAMPLE_STRING: v8::OneByteConst =
  v8::String::create_external_onebyte_const(b"const static");

#[test]
fn external_strings() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // Parse JSON from an external string
  let json_static = b"{\"a\": 1, \"b\": 2}";
  let json_external =
    v8::String::new_external_onebyte_static(scope, json_static).unwrap();
  let maybe_value = v8::json::parse(scope, json_external);
  assert!(maybe_value.is_some());
  // Check length
  assert!(json_external.length() == 16);
  // Externality checks
  assert!(json_external.is_external());
  assert!(json_external.is_external_onebyte());
  assert!(!json_external.is_external_twobyte());
  assert!(json_external.is_onebyte());
  assert!(json_external.contains_only_onebyte());

  // In & out
  let hello =
    v8::String::new_external_onebyte_static(scope, b"hello world").unwrap();
  let rust_str = hello.to_rust_string_lossy(scope);
  assert_eq!(rust_str, "hello world");
  // Externality checks
  assert!(hello.is_external());
  assert!(hello.is_external_onebyte());
  assert!(!hello.is_external_twobyte());
  assert!(hello.is_onebyte());
  assert!(hello.contains_only_onebyte());

  // Two-byte static
  let two_byte = v8::String::new_external_twobyte_static(
    scope,
    &[0xDD95, 0x0020, 0xD83E, 0xDD95],
  )
  .unwrap();
  let rust_str = two_byte.to_rust_string_lossy(scope);
  assert_eq!(rust_str, "\u{FFFD} 🦕");
  assert!(two_byte.length() == 4);
  // Externality checks
  assert!(two_byte.is_external());
  assert!(!two_byte.is_external_onebyte());
  assert!(two_byte.is_external_twobyte());
  assert!(!two_byte.is_onebyte());
  assert!(!two_byte.contains_only_onebyte());

  // two-byte "internal" test
  let gradients = v8::String::new(scope, "∇gradients").unwrap();
  assert!(!gradients.is_external());
  assert!(!gradients.is_external_onebyte());
  assert!(!gradients.is_external_twobyte());
  assert!(!gradients.is_onebyte());
  assert!(!gradients.contains_only_onebyte());

  // one-byte "internal" test
  let latin1 = v8::String::new(scope, "latin-1").unwrap();
  assert!(!latin1.is_external());
  assert!(!latin1.is_external_onebyte());
  assert!(!latin1.is_external_twobyte());
  assert!(latin1.is_onebyte());
  assert!(latin1.contains_only_onebyte());

  // one-byte "const" test
  {
    assert_eq!(EXAMPLE_STRING.as_bytes(), b"const static");
    let const_ref_string =
      v8::String::new_from_onebyte_const(scope, &EXAMPLE_STRING).unwrap();
    assert!(const_ref_string.is_external());
    assert!(const_ref_string.is_external_onebyte());
    assert!(!const_ref_string.is_external_twobyte());
    assert!(const_ref_string.is_onebyte());
    assert!(const_ref_string.contains_only_onebyte());
    assert!(
      const_ref_string
        .strict_equals(v8::String::new(scope, "const static").unwrap().into())
    );
  }
}

#[test]
fn counter_lookup_callback() {
  #[derive(Eq, PartialEq, Hash)]
  struct Name(*const c_char);
  struct Count(*mut i32);

  unsafe impl Send for Name {}
  unsafe impl Send for Count {}

  static MAP: LazyLock<Arc<Mutex<HashMap<Name, Count>>>> =
    LazyLock::new(Arc::default);

  // |name| points to a static zero-terminated C string.
  extern "C" fn callback(name: *const c_char) -> *mut i32 {
    MAP
      .lock()
      .unwrap()
      .entry(Name(name))
      .or_insert_with(|| Count(Box::leak(Box::new(0))))
      .0
  }

  let _setup_guard = setup::parallel_test();
  let params = v8::CreateParams::default().counter_lookup_callback(callback);
  let isolate = &mut v8::Isolate::new(params);
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);
  let _ = eval(scope, "console.log(42);").unwrap();

  let count = MAP
    .lock()
    .unwrap()
    .iter()
    .find_map(|(name, count)| {
      let name = unsafe { CStr::from_ptr(name.0) };
      // Note: counter names start with a "c:" prefix.
      if "c:V8.CompilationCacheMisses" == name.to_string_lossy() {
        Some(unsafe { *count.0 })
      } else {
        None
      }
    })
    .unwrap();

  assert_ne!(count, 0);
}

#[cfg(not(target_os = "android"))]
#[test]
fn compiled_wasm_module() {
  let _setup_guard = setup::parallel_test();

  let compiled_module = {
    let isolate = &mut v8::Isolate::new(Default::default());
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let wire_bytes = &[
      0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x07, 0x03, 0x66,
      0x6F, 0x6F, 0x62, 0x61, 0x72,
    ];
    let module = v8::WasmModuleObject::compile(scope, wire_bytes).unwrap();

    module.get_compiled_module()
  };

  assert_eq!(
    compiled_module.get_wire_bytes_ref(),
    &[
      0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x07, 0x03, 0x66,
      0x6F, 0x6F, 0x62, 0x61, 0x72
    ]
  );
  assert_eq!(compiled_module.source_url(), "wasm://wasm/a1d4c596");

  {
    let isolate = &mut v8::Isolate::new(Default::default());
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let global = context.global(scope);

    let module =
      v8::WasmModuleObject::from_compiled_module(scope, &compiled_module)
        .unwrap();

    let key = v8::String::new(scope, "module").unwrap().into();
    global.set(scope, key, module.into());

    let foo_ab: v8::Local<v8::ArrayBuffer> =
      eval(scope, "WebAssembly.Module.customSections(module, 'foo')[0]")
        .unwrap()
        .try_into()
        .unwrap();
    let foo_bs = foo_ab.get_backing_store();
    let foo_section = unsafe {
      std::slice::from_raw_parts(
        foo_bs.data().unwrap().as_ptr() as *mut u8,
        foo_bs.byte_length(),
      )
    };
    assert_eq!(foo_section, b"bar");
  }
}

#[test]
fn function_names() {
  let _setup_guard = setup::parallel_test();

  // Setup isolate
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // Rust function
  fn callback(
    scope: &mut v8::PinScope,
    _args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    rv.set(v8::Integer::new(scope, 42).into());
  }

  // named v8 function
  {
    let key = v8::String::new(scope, "magicFn").unwrap();
    let name = v8::String::new(scope, "fooBar").unwrap();
    let tmpl = v8::FunctionTemplate::new(scope, callback);
    let func = tmpl.get_function(scope).unwrap();
    func.set_name(name);

    let global = context.global(scope);
    global.set(scope, key.into(), func.into());
    let is_42: v8::Local<v8::Boolean> =
      eval(scope, "magicFn() === 42").unwrap().try_into().unwrap();
    assert!(is_42.is_true());
    let js_str: v8::Local<v8::String> = eval(scope, "magicFn.toString()")
      .unwrap()
      .try_into()
      .unwrap();
    assert_eq!(
      js_str.to_rust_string_lossy(scope),
      "function fooBar() { [native code] }"
    );
    let v8_name = func.get_name(scope);
    assert_eq!(v8_name.to_rust_string_lossy(scope), "fooBar");
  }

  // anon v8 function
  {
    let key = v8::String::new(scope, "anonFn").unwrap();
    let tmpl = v8::FunctionTemplate::new(scope, callback);
    let func = tmpl.get_function(scope).unwrap();

    let global = context.global(scope);
    global.set(scope, key.into(), func.into());
    let is_42: v8::Local<v8::Boolean> =
      eval(scope, "anonFn() === 42").unwrap().try_into().unwrap();
    assert!(is_42.is_true());
    let js_str: v8::Local<v8::String> = eval(scope, "anonFn.toString()")
      .unwrap()
      .try_into()
      .unwrap();
    assert_eq!(
      js_str.to_rust_string_lossy(scope),
      "function () { [native code] }"
    );
    let v8_name = func.get_name(scope);
    assert_eq!(v8_name.to_rust_string_lossy(scope), "");
  }
}

// https://github.com/denoland/rusty_v8/issues/849
#[test]
#[cfg(not(feature = "v8_enable_sandbox"))]
fn backing_store_from_empty_boxed_slice() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = v8::ContextScope::new(&mut scope, context);

  let store = v8::ArrayBuffer::new_backing_store_from_boxed_slice(Box::new([]))
    .make_shared();
  let _ = v8::ArrayBuffer::with_backing_store(&scope, &store);
}

#[test]
#[cfg(not(feature = "v8_enable_sandbox"))]
fn backing_store_from_empty_vec() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = v8::ContextScope::new(&mut scope, context);

  let store =
    v8::ArrayBuffer::new_backing_store_from_vec(Vec::new()).make_shared();
  let _ = v8::ArrayBuffer::with_backing_store(&scope, &store);
}

#[test]
#[cfg(not(feature = "v8_enable_sandbox"))]
fn backing_store_data() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = v8::ContextScope::new(&mut scope, context);

  let v = vec![1, 2, 3, 4, 5];
  let len = v.len();
  let store = v8::ArrayBuffer::new_backing_store_from_vec(v).make_shared();
  let buf = v8::ArrayBuffer::with_backing_store(&scope, &store);
  assert_eq!(buf.byte_length(), len);
  assert!(buf.data().is_some());
  assert_eq!(
    unsafe {
      std::slice::from_raw_parts_mut(
        buf.data().unwrap().cast::<u8>().as_ptr(),
        len,
      )
    },
    &[1, 2, 3, 4, 5]
  );
}

#[test]
#[cfg(not(feature = "v8_enable_sandbox"))]
fn backing_store_resizable() {
  let _setup_guard = setup::parallel_test();

  let v = vec![1, 2, 3, 4, 5];
  let store_fixed =
    v8::ArrayBuffer::new_backing_store_from_vec(v).make_shared();
  assert!(!store_fixed.is_resizable_by_user_javascript());

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let mut scope = v8::ContextScope::new(&mut scope, context);

  let ab_val =
    eval(&mut scope, "new ArrayBuffer(100, {maxByteLength: 200})").unwrap();
  assert!(ab_val.is_array_buffer());
  let ab = v8::Local::<v8::ArrayBuffer>::try_from(ab_val).unwrap();
  let store_resizable = ab.get_backing_store();
  assert!(store_resizable.is_resizable_by_user_javascript());
}

#[test]
fn current_stack_trace() {
  let _setup_guard = setup::parallel_test();

  // Setup isolate
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // A simple JS-facing function that returns its call depth, max of 5
  fn call_depth(
    scope: &mut v8::PinScope,
    _args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    let stack = v8::StackTrace::current_stack_trace(scope, 5).unwrap();
    let count = stack.get_frame_count();
    rv.set(v8::Integer::new(scope, count as i32).into());
  }

  let key = v8::String::new(scope, "callDepth").unwrap();
  let tmpl = v8::FunctionTemplate::new(scope, call_depth);
  let func = tmpl.get_function(scope).unwrap();
  let global = context.global(scope);
  global.set(scope, key.into(), func.into());

  let top_level = eval(scope, "callDepth()")
    .unwrap()
    .uint32_value(scope)
    .unwrap();
  assert_eq!(top_level, 1);

  let nested = eval(scope, "(_ => (_ => callDepth())())()")
    .unwrap()
    .uint32_value(scope)
    .unwrap();
  assert_eq!(nested, 3);

  let too_deep = eval(
    scope,
    "(_ => (_ => (_ => (_ => (_ => (_ => (_ => callDepth())())())())())())())()",
  )
  .unwrap()
  .uint32_value(scope)
  .unwrap();
  assert_eq!(too_deep, 5);
}

#[test]
fn current_script_name_or_source_url() {
  let _setup_guard = setup::parallel_test();

  static USED: AtomicBool = AtomicBool::new(false);

  fn analyze_script_url_in_stack(
    scope: &mut v8::PinScope,
    _args: v8::FunctionCallbackArguments,
    _rv: v8::ReturnValue<v8::Value>,
  ) {
    let maybe_name = v8::StackTrace::current_script_name_or_source_url(scope);
    assert!(maybe_name.is_some());
    USED.store(true, Ordering::Relaxed);
    assert_eq!(maybe_name.unwrap().to_rust_string_lossy(scope), "foo.js");
  }

  // Setup isolate
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let key = v8::String::new(scope, "analyzeScriptURLInStack").unwrap();
  let tmpl = v8::FunctionTemplate::new(scope, analyze_script_url_in_stack);
  let obj_template = v8::ObjectTemplate::new(scope);
  obj_template.set(key.into(), tmpl.into());
  let context = v8::Context::new(
    scope,
    v8::ContextOptions {
      global_template: Some(obj_template),
      ..Default::default()
    },
  );

  let scope = &mut v8::ContextScope::new(scope, context);
  let src = r#"function foo() {
    analyzeScriptURLInStack();
  }
  foo();"#;
  let resource_name = v8::String::new(scope, "foo.js").unwrap();
  let resource_line_offset = 4;
  let resource_column_offset = 5;
  let resource_is_shared_cross_origin = true;
  let script_id = 123;
  let source_map_url = v8::String::new(scope, "source_map_url").unwrap();
  let resource_is_opaque = true;
  let is_wasm = false;
  let is_module = false;

  let script_origin = v8::ScriptOrigin::new(
    scope,
    resource_name.into(),
    resource_line_offset,
    resource_column_offset,
    resource_is_shared_cross_origin,
    script_id,
    Some(source_map_url.into()),
    resource_is_opaque,
    is_wasm,
    is_module,
    None,
  );
  let source = v8::String::new(scope, src).unwrap();
  let script =
    v8::Script::compile(scope, source, Some(&script_origin)).unwrap();
  script.run(scope).unwrap();
  assert!(USED.load(Ordering::Relaxed));
}

#[test]
fn instance_of() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = v8::ContextScope::new(&mut scope, context);
  let global = context.global(&scope);
  let array_name = v8::String::new(&scope, "Array").unwrap();
  let array_constructor = global.get(&scope, array_name.into()).unwrap();
  let array_constructor =
    v8::Local::<v8::Object>::try_from(array_constructor).unwrap();
  let array: v8::Local<v8::Value> =
    v8::Array::new_with_elements(&scope, &[]).into();

  assert!(array.instance_of(&scope, array_constructor).unwrap());
}

#[test]
fn get_default_locale() {
  v8::icu::set_default_locale("nb_NO");
  let default_locale = v8::icu::get_language_tag();
  assert_eq!(default_locale, "nb-NO");
}

#[test]
fn weak_handle() {
  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let weak = {
    v8::scope!(let scope, scope);

    let local = v8::Object::new(scope);

    let weak = v8::Weak::new(scope, local);
    assert!(!weak.is_empty());
    assert_eq!(weak, local);
    assert_eq!(weak.to_local(scope), Some(local));

    weak
  };

  v8::scope!(let scope, scope);

  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);

  assert!(weak.is_empty());
  assert_eq!(weak.to_local(scope), None);
}

#[test]
fn finalizers() {
  use std::cell::Cell;
  use std::ops::Deref;
  use std::rc::Rc;

  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // The finalizer for a dropped Weak is never called.
  {
    {
      v8::scope!(let scope, scope);

      let local = v8::Object::new(scope);
      let _ =
        v8::Weak::with_finalizer(scope, local, Box::new(|_| unreachable!()));
    }

    v8::scope!(let scope, scope);

    scope
      .request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  }

  let finalizer_called = Rc::new(Cell::new(false));
  let weak = {
    v8::scope!(let scope, scope);

    let local = v8::Object::new(scope);

    // We use a channel to send data into the finalizer without having to worry
    // about lifetimes.
    let (tx, rx) = std::sync::mpsc::sync_channel::<(
      Rc<v8::Weak<v8::Object>>,
      Rc<Cell<bool>>,
    )>(1);

    let weak = Rc::new(v8::Weak::with_finalizer(
      scope,
      local,
      Box::new(move |_| {
        let (weak, finalizer_called) = rx.try_recv().unwrap();
        finalizer_called.set(true);
        assert!(weak.is_empty());
      }),
    ));

    tx.send((weak.clone(), finalizer_called.clone())).unwrap();

    assert!(!weak.is_empty());
    assert_eq!(weak.deref(), &local);
    assert_eq!(weak.to_local(scope), Some(local));

    weak
  };

  v8::scope!(let scope, scope);

  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  assert!(weak.is_empty());
  assert!(finalizer_called.get());
}

#[test]
fn guaranteed_finalizers() {
  // Test that guaranteed finalizers behave the same as regular finalizers for
  // everything except being guaranteed.

  use std::cell::Cell;
  use std::ops::Deref;
  use std::rc::Rc;

  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // The finalizer for a dropped Weak is never called.
  {
    {
      v8::scope!(let scope, scope);

      let local = v8::Object::new(scope);
      let _ = v8::Weak::with_guaranteed_finalizer(
        scope,
        local,
        Box::new(|| unreachable!()),
      );
    }

    v8::scope!(let scope, scope);

    scope
      .request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  }

  let finalizer_called = Rc::new(Cell::new(false));
  let weak = {
    v8::scope!(let scope, scope);

    let local = v8::Object::new(scope);

    // We use a channel to send data into the finalizer without having to worry
    // about lifetimes.
    let (tx, rx) = std::sync::mpsc::sync_channel::<(
      Rc<v8::Weak<v8::Object>>,
      Rc<Cell<bool>>,
    )>(1);

    let weak = Rc::new(v8::Weak::with_guaranteed_finalizer(
      scope,
      local,
      Box::new(move || {
        let (weak, finalizer_called) = rx.try_recv().unwrap();
        finalizer_called.set(true);
        assert!(weak.is_empty());
      }),
    ));

    tx.send((weak.clone(), finalizer_called.clone())).unwrap();

    assert!(!weak.is_empty());
    assert_eq!(weak.deref(), &local);
    assert_eq!(weak.to_local(scope), Some(local));

    weak
  };

  v8::scope!(let scope, scope);

  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  assert!(weak.is_empty());
  assert!(finalizer_called.get());
}

#[test]
fn weak_from_global() {
  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = {
    v8::scope!(let scope, scope);

    let object = v8::Object::new(scope);
    v8::Global::new(scope, object)
  };

  let weak = v8::Weak::new(scope, &global);
  assert!(!weak.is_empty());
  assert_eq!(weak.to_global(scope).unwrap(), global);

  drop(global);
  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  assert!(weak.is_empty());
}

#[test]
fn weak_from_into_raw() {
  use std::cell::Cell;
  use std::rc::Rc;

  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let finalizer_called = Rc::new(Cell::new(false));

  assert_eq!(v8::Weak::<v8::Object>::empty(scope).into_raw(), None);
  assert!(unsafe { v8::Weak::<v8::Object>::from_raw(scope, None) }.is_empty());

  // regular back and forth
  {
    finalizer_called.take();
    let (weak1, weak2) = {
      v8::scope!(let scope, scope);

      let local = v8::Object::new(scope);
      let weak = v8::Weak::new(scope, local);
      let weak_with_finalizer = v8::Weak::with_finalizer(
        scope,
        local,
        Box::new({
          let finalizer_called = finalizer_called.clone();
          move |_| {
            finalizer_called.set(true);
          }
        }),
      );
      let raw1 = weak.into_raw();
      let raw2 = weak_with_finalizer.into_raw();
      assert!(raw1.is_some());
      assert!(raw2.is_some());
      let weak1 = unsafe { v8::Weak::from_raw(scope, raw1) };
      let weak2 = unsafe { v8::Weak::from_raw(scope, raw2) };
      assert_eq!(weak1.to_local(scope), Some(local));
      assert_eq!(weak2.to_local(scope), Some(local));
      assert!(!finalizer_called.get());
      (weak1, weak2)
    };
    scope
      .request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
    assert!(weak1.is_empty());
    assert!(weak2.is_empty());
    assert!(finalizer_called.get());
  }

  // into_raw from a GC'd pointer
  {
    let weak = {
      v8::scope!(let scope, scope);

      let local = v8::Object::new(scope);
      v8::Weak::new(scope, local)
    };
    assert!(!weak.is_empty());
    scope
      .request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
    assert!(weak.is_empty());
    assert_eq!(weak.into_raw(), None);
  }

  // It's fine if there's a GC while the Weak is leaked.
  {
    finalizer_called.take();
    let (weak, weak_with_finalizer) = {
      v8::scope!(let scope, scope);

      let local = v8::Object::new(scope);
      let weak = v8::Weak::new(scope, local);
      let weak_with_finalizer = v8::Weak::with_finalizer(
        scope,
        local,
        Box::new({
          let finalizer_called = finalizer_called.clone();
          move |_| {
            finalizer_called.set(true);
          }
        }),
      );
      (weak, weak_with_finalizer)
    };
    assert!(!weak.is_empty());
    assert!(!weak_with_finalizer.is_empty());
    assert!(!finalizer_called.get());
    let raw1 = weak.into_raw();
    let raw2 = weak_with_finalizer.into_raw();
    assert!(raw1.is_some());
    assert!(raw2.is_some());
    scope
      .request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
    assert!(finalizer_called.get());
    let weak1 = unsafe { v8::Weak::from_raw(scope, raw1) };
    let weak2 = unsafe { v8::Weak::from_raw(scope, raw2) };
    assert!(weak1.is_empty());
    assert!(weak2.is_empty());
  }

  // Leaking a Weak will not crash the isolate.
  {
    v8::scope!(let scope, scope);

    let local = v8::Object::new(scope);
    v8::Weak::new(scope, local).into_raw();
    v8::Weak::with_finalizer(scope, local, Box::new(|_| {})).into_raw();
    scope
      .request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  }
  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
}

#[test]
fn drop_weak_from_raw_in_finalizer() {
  use std::cell::Cell;
  use std::rc::Rc;

  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let weak_ptr = Rc::new(Cell::new(None));
  let finalized = Rc::new(Cell::new(false));

  {
    v8::scope!(let scope, scope);

    let local = v8::Object::new(scope);
    let weak = v8::Weak::with_finalizer(
      scope,
      local,
      Box::new({
        let weak_ptr = weak_ptr.clone();
        let finalized = finalized.clone();
        move |isolate| {
          let weak_ptr = weak_ptr.get().unwrap();
          let weak: v8::Weak<v8::Object> =
            unsafe { v8::Weak::from_raw(isolate, Some(weak_ptr)) };
          drop(weak);
          finalized.set(true);
        }
      }),
    );
    weak_ptr.set(weak.into_raw());
  }

  assert!(!finalized.get());
  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  assert!(finalized.get());
}

#[test]
fn finalizer_on_kept_global() {
  // If a global is kept alive after an isolate is dropped, regular finalizers
  // won't be called, but guaranteed ones will.

  use std::cell::Cell;
  use std::rc::Rc;

  let _setup_guard = setup::parallel_test();

  let global;
  let weak1;
  let weak2;
  let regular_finalized = Rc::new(Cell::new(false));
  let guaranteed_finalized = Rc::new(Cell::new(false));

  {
    let isolate = &mut v8::Isolate::new(Default::default());
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let object = v8::Object::new(scope);
    global = v8::Global::new(scope, object);
    weak1 = v8::Weak::with_finalizer(
      scope,
      object,
      Box::new({
        let finalized = regular_finalized.clone();
        move |_| finalized.set(true)
      }),
    );
    weak2 = v8::Weak::with_guaranteed_finalizer(
      scope,
      object,
      Box::new({
        let guaranteed_finalized = guaranteed_finalized.clone();
        move || guaranteed_finalized.set(true)
      }),
    );
  }

  assert!(weak1.is_empty());
  assert!(weak2.is_empty());
  assert!(!regular_finalized.get());
  assert!(guaranteed_finalized.get());
  drop(weak1);
  drop(weak2);
  drop(global);
}

#[test]
fn isolate_slot_drop_can_access_annex_during_teardown() {
  let _setup_guard = setup::parallel_test();

  struct DropCheck {
    isolate: v8::UnsafeRawIsolatePtr,
  }

  impl Drop for DropCheck {
    fn drop(&mut self) {
      let isolate =
        unsafe { v8::Isolate::ref_from_raw_isolate_ptr(&self.isolate) };
      let handle = isolate.thread_safe_handle();
      assert!(
        !handle.cancel_terminate_execution(),
        "slot Drop should observe a disposed IsolateHandle"
      );
    }
  }

  {
    let isolate = &mut v8::Isolate::new(Default::default());
    let isolate_ptr = unsafe { isolate.as_raw_isolate_ptr() };
    isolate.set_slot(DropCheck {
      isolate: isolate_ptr,
    });
  }
}

#[test]
fn isolate_data_slots() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());

  assert_eq!(isolate.get_number_of_data_slots(), 3);

  let expected0 = "Bla";
  isolate.set_data(0, &expected0 as *const _ as *mut &str as *mut c_void);

  let expected1 = 123.456f64;
  isolate.set_data(1, &expected1 as *const _ as *mut f64 as *mut c_void);

  let actual0 = isolate.get_data(0) as *mut &str;
  let actual0 = unsafe { *actual0 };
  assert_eq!(actual0, expected0);

  let actual1 = isolate.get_data(1) as *mut f64;
  let actual1 = unsafe { *actual1 };
  assert_eq!(actual1, expected1);
}

#[test]
fn context_embedder_data() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  let global_context;

  let expected0 = "Bla";
  let expected1 = 123.456f64;
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());

    unsafe {
      context.set_aligned_pointer_in_embedder_data(
        0,
        &expected0 as *const _ as *mut &str as *mut c_void,
      );
      context.set_aligned_pointer_in_embedder_data(
        1,
        &expected1 as *const _ as *mut f64 as *mut c_void,
      );
    }

    global_context = v8::Global::new(scope, context);
  }

  {
    v8::scope!(let scope, isolate);

    let context = unsafe { global_context.open(scope) };
    let actual0 =
      context.get_aligned_pointer_from_embedder_data(0) as *mut &str;
    let actual0 = unsafe { *actual0 };
    assert_eq!(actual0, expected0);

    let actual1 = context.get_aligned_pointer_from_embedder_data(1) as *mut f64;
    let actual1 = unsafe { *actual1 };
    assert_eq!(actual1, expected1);
  }
}

#[test]
fn host_create_shadow_realm_context_callback() {
  let _setup_guard = setup::parallel_test();

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  {
    v8::tc_scope!(let tc_scope, scope);

    assert!(eval(tc_scope, "new ShadowRealm()").is_none());
    assert!(tc_scope.has_caught());
  }

  struct CheckData {
    callback_called: bool,
    main_context: v8::Global<v8::Context>,
  }

  let main_context = v8::Global::new(scope, context);
  scope.set_slot(CheckData {
    callback_called: false,
    main_context,
  });

  scope.set_host_create_shadow_realm_context_callback(|scope| {
    let main_context = {
      let data = scope.get_slot_mut::<CheckData>().unwrap();
      data.callback_called = true;
      data.main_context.clone()
    };
    assert_eq!(scope.get_current_context(), main_context);

    // Can't return None without throwing.
    let message = v8::String::new(scope, "Unsupported").unwrap();
    let exception = v8::Exception::type_error(scope, message);
    scope.throw_exception(exception);
    None
  });

  {
    v8::tc_scope!(let tc_scope, scope);

    assert!(eval(tc_scope, "new ShadowRealm()").is_none());
    assert!(tc_scope.has_caught());
    assert!(tc_scope.get_slot::<CheckData>().unwrap().callback_called);
  }

  scope.set_host_create_shadow_realm_context_callback(|scope| {
    let main_context = {
      let data = scope.get_slot_mut::<CheckData>().unwrap();
      data.callback_called = true;
      data.main_context.clone()
    };
    assert_eq!(scope.get_current_context(), main_context);

    let new_context = v8::Context::new(scope, Default::default());
    {
      let scope = &mut v8::ContextScope::new(scope, new_context);
      let global = new_context.global(scope);
      let key = v8::String::new(scope, "test").unwrap();
      let value = v8::Integer::new(scope, 42);
      global.set(scope, key.into(), value.into()).unwrap();
    }
    Some(new_context)
  });

  let value =
    eval(scope, "new ShadowRealm().evaluate(`globalThis.test`)").unwrap();
  assert_eq!(value.uint32_value(scope), Some(42));
  assert!(scope.get_slot::<CheckData>().unwrap().callback_called);
}

#[test]
fn test_fast_calls() {
  static mut WHO: &str = "none";
  fn fast_fn(
    _recv: v8::Local<v8::Object>,
    a: u32,
    b: u32,
    options: &v8::fast_api::FastApiCallbackOptions,
  ) -> u32 {
    let _scope = unsafe { v8::CallbackScope::new(options) };
    unsafe { WHO = "fast" };
    a + b
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Uint32.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::Uint32.as_info(),
        fast_api::Type::Uint32.as_info(),
        fast_api::Type::CallbackOptions.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  fn slow_fn(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    unsafe { WHO = "slow" };
    let a = args.get(0).uint32_value(scope).unwrap();
    let b = args.get(1).uint32_value(scope).unwrap();
    rv.set_uint32(a + b);
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);

  let template =
    v8::FunctionTemplate::builder(slow_fn).build_fast(scope, &[FAST_TEST]);

  let name = v8::String::new(scope, "func").unwrap();
  let value = template.get_function(scope).unwrap();
  global.set(scope, name.into(), value.into()).unwrap();
  let source = r#"
    function f(x, y) { return func(x, y); }
    %PrepareFunctionForOptimization(f);
    if (42 !== f(19, 23)) throw "unexpected";
  "#;
  eval(scope, source).unwrap();
  assert_eq!("slow", unsafe { WHO });

  let source = r#"
    %OptimizeFunctionOnNextCall(f);
    if (42 !== f(19, 23)) throw "unexpected";
  "#;
  eval(scope, source).unwrap();
  assert_eq!("fast", unsafe { WHO });
}

#[test]
fn test_fast_calls_empty_buffer() {
  static mut WHO: &str = "none";
  unsafe fn fast_fn(
    _recv: v8::Local<v8::Object>,
    buffer: v8::Local<v8::Value>,
  ) {
    assert_eq!(unsafe { WHO }, "slow");
    unsafe {
      WHO = "fast";
    }
    assert_eq!(
      0,
      buffer
        .cast::<v8::Uint8Array>()
        .get_contents(&mut [0; v8::TYPED_ARRAY_MAX_SIZE_IN_HEAP])
        .len()
    );
  }

  fn slow_fn(
    _scope: &mut v8::PinScope,
    _args: v8::FunctionCallbackArguments,
    _rv: v8::ReturnValue<v8::Value>,
  ) {
    unsafe {
      WHO = "slow";
    }
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Void.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::V8Value.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);

  let template =
    v8::FunctionTemplate::builder(slow_fn).build_fast(scope, &[FAST_TEST]);

  let name = v8::String::new(scope, "func").unwrap();
  let value = template.get_function(scope).unwrap();
  global.set(scope, name.into(), value.into()).unwrap();
  let source = r#"
    function f(arr) { func(arr); }
    %PrepareFunctionForOptimization(f);
    f(new Uint8Array(0));
    %OptimizeFunctionOnNextCall(f);
    f(new Uint8Array(0));
  "#;
  eval(scope, source).unwrap();
  assert_eq!(unsafe { WHO }, "fast");
}

#[test]
fn test_fast_calls_sequence() {
  static mut WHO: &str = "none";
  fn fast_fn(
    _recv: v8::Local<v8::Object>,
    a: u32,
    b: u32,
    array: v8::Local<v8::Array>,
  ) -> u32 {
    unsafe { WHO = "fast" };
    assert_eq!(array.length(), 2);
    a + b + array.length()
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Uint32.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::Uint32.as_info(),
        fast_api::Type::Uint32.as_info(),
        fast_api::Type::V8Value.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  fn slow_fn(
    scope: &mut v8::PinScope,
    _: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    unsafe { WHO = "slow" };
    rv.set(v8::Boolean::new(scope, false).into());
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);

  let template =
    v8::FunctionTemplate::builder(slow_fn).build_fast(scope, &[FAST_TEST]);

  let name = v8::String::new(scope, "func").unwrap();
  let value = template.get_function(scope).unwrap();
  global.set(scope, name.into(), value.into()).unwrap();
  let source = r#"
  function f(x, y, data) { return func(x, y, data); }
  %PrepareFunctionForOptimization(f);
  const arr = [3, 4];
  f(1, 2, arr);
"#;
  eval(scope, source).unwrap();
  assert_eq!("slow", unsafe { WHO });

  let source = r#"
    %OptimizeFunctionOnNextCall(f);
    f(1, 2, arr);
  "#;
  eval(scope, source).unwrap();
  assert_eq!("fast", unsafe { WHO });
}

#[test]
fn test_fast_calls_arraybuffer() {
  static mut WHO: &str = "none";
  fn fast_fn(
    _recv: v8::Local<v8::Object>,
    a: u32,
    b: u32,
    data: v8::Local<v8::Value>,
  ) -> u32 {
    unsafe { WHO = "fast" };
    let data = data.cast::<v8::Uint32Array>();
    let contents =
      data.get_contents(&mut [0; v8::TYPED_ARRAY_MAX_SIZE_IN_HEAP]);
    let (x, contents, y) = unsafe { contents.align_to::<u32>() };
    assert_eq!(x.len(), 0);
    assert_eq!(y.len(), 0);
    a + b + contents[0]
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Uint32.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::Uint32.as_info(),
        fast_api::Type::Uint32.as_info(),
        fast_api::Type::V8Value.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  fn slow_fn(
    scope: &mut v8::PinScope,
    _: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    unsafe { WHO = "slow" };
    rv.set(v8::Boolean::new(scope, false).into());
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);

  let template =
    v8::FunctionTemplate::builder(slow_fn).build_fast(scope, &[FAST_TEST]);

  let name = v8::String::new(scope, "func").unwrap();
  let value = template.get_function(scope).unwrap();
  global.set(scope, name.into(), value.into()).unwrap();
  let source = r#"
  function f(x, y, data) { return func(x, y, data); }
  %PrepareFunctionForOptimization(f);
  const arr = new Uint32Array([3, 4]);
  f(1, 2, arr);
"#;
  eval(scope, source).unwrap();
  assert_eq!("slow", unsafe { WHO });

  let source = r#"
    %OptimizeFunctionOnNextCall(f);
    f(1, 2, arr);
  "#;
  eval(scope, source).unwrap();
  assert_eq!("fast", unsafe { WHO });
}

#[test]
fn test_fast_calls_typedarray() {
  static mut WHO: &str = "none";
  fn fast_fn(_recv: v8::Local<v8::Object>, data: v8::Local<v8::Value>) -> u32 {
    unsafe { WHO = "fast" };
    let data = data.cast::<v8::Uint8Array>();
    let contents =
      data.get_contents(&mut [0; v8::TYPED_ARRAY_MAX_SIZE_IN_HEAP]);
    let first = contents[0];
    let second = contents[1];
    let third = contents[2];
    assert_eq!(first, 4);
    assert_eq!(second, 5);
    assert_eq!(third, 6);
    let sum = first + second + third;
    sum.into()
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Uint32.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::V8Value.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  fn slow_fn(
    scope: &mut v8::PinScope,
    _: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    unsafe { WHO = "slow" };
    rv.set(v8::Boolean::new(scope, false).into());
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);

  let template =
    v8::FunctionTemplate::builder(slow_fn).build_fast(scope, &[FAST_TEST]);

  let name = v8::String::new(scope, "func").unwrap();
  let value = template.get_function(scope).unwrap();
  global.set(scope, name.into(), value.into()).unwrap();
  let source = r#"
  function f(data) { return func(data); }
  %PrepareFunctionForOptimization(f);
  const arr = new Uint8Array([4, 5, 6]);
  f(arr);
"#;
  eval(scope, source).unwrap();
  assert_eq!("slow", unsafe { WHO });

  let source = r#"
    %OptimizeFunctionOnNextCall(f);
    const result = f(arr);
    if (result != 15) {
      throw new Error("wrong result");
    }
  "#;
  eval(scope, source).unwrap();
  assert_eq!("fast", unsafe { WHO });
}

#[test]
fn test_fast_calls_reciever() {
  static mut WHO: &str = "none";
  fn fast_fn(recv: v8::Local<v8::Object>) -> u32 {
    unsafe {
      WHO = "fast";
      let embedder_obj = recv.get_aligned_pointer_from_internal_field(0, 0);

      let i = *(embedder_obj as *const u32);
      assert_eq!(i, 69);
      i
    }
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Uint32.as_info(),
      &[fast_api::Type::V8Value.as_info()],
      fast_api::Int64Representation::Number,
    ),
  );

  fn slow_fn(
    scope: &mut v8::PinScope,
    _: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    unsafe { WHO = "slow" };
    rv.set(v8::Boolean::new(scope, false).into());
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(v8::CreateParams::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let object_template = v8::ObjectTemplate::new(scope);
  assert!(object_template.set_internal_field_count(1));

  let obj = object_template.new_instance(scope).unwrap();
  let embedder_obj = Box::into_raw(Box::new(69u32));
  obj.set_aligned_pointer_in_internal_field(0, embedder_obj as _, 0);

  let template =
    v8::FunctionTemplate::builder(slow_fn).build_fast(scope, &[FAST_TEST]);

  let name = v8::String::new(scope, "method").unwrap();
  let value = template.get_function(scope).unwrap();
  obj.set(scope, name.into(), value.into()).unwrap();

  let obj_str = v8::String::new(scope, "obj").unwrap();
  let global = context.global(scope);
  global.set(scope, obj_str.into(), obj.into()).unwrap();

  let source = r#"
  function f() { return obj.method(); }
  %PrepareFunctionForOptimization(f);
  f();
"#;
  eval(scope, source).unwrap();
  assert_eq!("slow", unsafe { WHO });

  let source = r#"
    %OptimizeFunctionOnNextCall(f);
    f();
  "#;
  eval(scope, source).unwrap();
  assert_eq!("fast", unsafe { WHO });
}

#[test]
fn test_fast_calls_overload() {
  static mut WHO: &str = "none";
  fn fast_fn(_recv: v8::Local<v8::Object>, p0: u32) {
    unsafe { WHO = "fast_fn" };
    assert_eq!(p0, 1);
  }

  fn fast_fn2(_recv: v8::Local<v8::Object>, p0: u32, p1: u32) {
    unsafe { WHO = "fast_fn2" };
    assert_eq!(p0, 1);
    assert_eq!(p1, 2);
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Void.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::Uint32.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  const FAST_TEST2: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn2 as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Void.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::Uint32.as_info(),
        fast_api::Type::Uint32.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  fn slow_fn(
    scope: &mut v8::PinScope,
    _: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    unsafe { WHO = "slow" };
    rv.set(v8::Boolean::new(scope, false).into());
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);

  let template = v8::FunctionTemplate::builder(slow_fn)
    .build_fast(scope, &[FAST_TEST, FAST_TEST2]);

  let name = v8::String::new(scope, "func").unwrap();
  let value = template.get_function(scope).unwrap();
  global.set(scope, name.into(), value.into()).unwrap();
  let source = r#"
  function f1(p0) { return func(p0); }
  function f2(p0, p1) { return func(p0, p1); }
  %PrepareFunctionForOptimization(f1);
  %PrepareFunctionForOptimization(f2);
  f1(1);
  f2(1, 2);
"#;
  eval(scope, source).unwrap();
  assert_eq!("slow", unsafe { WHO });

  let source = r#"
    %OptimizeFunctionOnNextCall(f1);
    f1(1);
  "#;
  eval(scope, source).unwrap();
  assert_eq!("fast_fn", unsafe { WHO });
  let source = r#"
    %OptimizeFunctionOnNextCall(f2);
    f2(1, 2);
  "#;
  eval(scope, source).unwrap();
  assert_eq!("fast_fn2", unsafe { WHO });
}

#[test]
fn test_fast_calls_callback_options_data() {
  static mut DATA: bool = false;
  unsafe fn fast_fn(
    _recv: v8::Local<v8::Object>,
    options: *mut fast_api::FastApiCallbackOptions,
  ) {
    let options = unsafe { &mut *options };
    if !options.data.is_external() {
      return;
    }

    let data =
      unsafe { v8::Local::<v8::External>::cast_unchecked(options.data) };
    let data = unsafe { &mut *(data.value() as *mut bool) };
    *data = true;
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Void.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::CallbackOptions.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  fn slow_fn(
    _: &mut v8::PinScope,
    _: v8::FunctionCallbackArguments,
    _: v8::ReturnValue<v8::Value>,
  ) {
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);
  let external = v8::External::new(scope, addr_of_mut!(DATA) as *mut c_void);

  let template = v8::FunctionTemplate::builder(slow_fn)
    .data(external.into())
    .build_fast(scope, &[FAST_TEST]);

  let name = v8::String::new(scope, "func").unwrap();
  let value = template.get_function(scope).unwrap();
  global.set(scope, name.into(), value.into()).unwrap();
  let source = r#"
  function f() { return func(); }
  %PrepareFunctionForOptimization(f);
  f();
"#;
  eval(scope, source).unwrap();
  assert!(unsafe { !DATA });

  let source = r#"
    %OptimizeFunctionOnNextCall(f);
    f();
  "#;
  eval(scope, source).unwrap();
  assert!(unsafe { DATA });
}

#[test]
fn test_detach_key() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // Object detach key
  {
    let detach_key = eval(scope, "({})").unwrap();
    assert!(detach_key.is_object());
    let buffer = v8::ArrayBuffer::new(scope, 1024);
    buffer.set_detach_key(detach_key);
    assert!(buffer.is_detachable());
    assert_eq!(buffer.detach(None), None);
    assert!(!buffer.was_detached());
    assert_eq!(buffer.detach(Some(detach_key)), Some(true));
    assert!(buffer.was_detached());
  }

  // External detach key
  {
    let mut rust_detach_key = Box::new(42usize);
    let v8_detach_key = v8::External::new(
      scope,
      &mut *rust_detach_key as *mut usize as *mut c_void,
    );
    let buffer = v8::ArrayBuffer::new(scope, 1024);
    buffer.set_detach_key(v8_detach_key.into());
    assert!(buffer.is_detachable());
    assert_eq!(buffer.detach(None), None);
    assert!(!buffer.was_detached());
    assert_eq!(buffer.detach(Some(v8_detach_key.into())), Some(true));
    assert!(buffer.was_detached());
  }

  // Undefined detach key
  {
    let buffer = v8::ArrayBuffer::new(scope, 1024);
    buffer.set_detach_key(v8::undefined(scope).into());
    assert!(buffer.is_detachable());
    assert_eq!(buffer.detach(Some(v8::undefined(scope).into())), Some(true));
    assert!(buffer.was_detached());
  }
}

#[test]
fn test_fast_calls_onebytestring() {
  static mut WHO: &str = "none";
  fn fast_fn(
    _recv: v8::Local<v8::Object>,
    data: *const fast_api::FastApiOneByteString,
  ) -> u32 {
    unsafe { WHO = "fast" };
    let data = unsafe { &*data }.as_bytes();
    assert_eq!(b"hello", data);
    data.len() as u32
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Uint32.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::SeqOneByteString.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  fn slow_fn(
    _: &mut v8::PinScope,
    _: v8::FunctionCallbackArguments,
    _: v8::ReturnValue<v8::Value>,
  ) {
    unsafe { WHO = "slow" };
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);

  let template =
    v8::FunctionTemplate::builder(slow_fn).build_fast(scope, &[FAST_TEST]);

  let name = v8::String::new(scope, "func").unwrap();
  let value = template.get_function(scope).unwrap();
  global.set(scope, name.into(), value.into()).unwrap();
  let source = r#"
  function f(data) { return func(data); }
  %PrepareFunctionForOptimization(f);
  const str = "hello";
  f(str);
"#;
  eval(scope, source).unwrap();
  assert_eq!("slow", unsafe { WHO });

  let source = r#"
    %OptimizeFunctionOnNextCall(f);
    const result = f(str);
    if (result != 5) {
      throw new Error("wrong result");
    }
  "#;
  eval(scope, source).unwrap();
  assert_eq!("fast", unsafe { WHO });
}

#[test]
fn test_fast_calls_i64representation() {
  static mut FAST_CALL_COUNT: u32 = 0;
  static mut SLOW_CALL_COUNT: u32 = 0;
  fn fast_fn(_recv: v8::Local<v8::Object>, a: u64, b: u64) -> u64 {
    unsafe { FAST_CALL_COUNT += 1 };
    assert_eq!(9007199254740991, a);
    assert_eq!(646, b);
    a * b
  }

  const FAST_TEST_NUMBER: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Uint64.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::Uint64.as_info(),
        fast_api::Type::Uint64.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  const FAST_TEST_BIGINT: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Uint64.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::Uint64.as_info(),
        fast_api::Type::Uint64.as_info(),
      ],
      fast_api::Int64Representation::BigInt,
    ),
  );

  fn slow_fn(
    _: &mut v8::PinScope,
    _: v8::FunctionCallbackArguments,
    _: v8::ReturnValue<v8::Value>,
  ) {
    unsafe { SLOW_CALL_COUNT += 1 };
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);

  let template_number = v8::FunctionTemplate::builder(slow_fn)
    .build_fast(scope, &[FAST_TEST_NUMBER]);
  let template_bigint = v8::FunctionTemplate::builder(slow_fn)
    .build_fast(scope, &[FAST_TEST_BIGINT]);

  let name_number = v8::String::new(scope, "func_number").unwrap();
  let name_bigint = v8::String::new(scope, "func_bigint").unwrap();
  let value_number = template_number.get_function(scope).unwrap();
  let value_bigint = template_bigint.get_function(scope).unwrap();
  global
    .set(scope, name_number.into(), value_number.into())
    .unwrap();
  global
    .set(scope, name_bigint.into(), value_bigint.into())
    .unwrap();
  let source = r#"
  function f(a, b) { return func_number(a, b); }
  %PrepareFunctionForOptimization(f);
  f(1, 2);
"#;
  eval(scope, source).unwrap();
  assert_eq!(1, unsafe { SLOW_CALL_COUNT });

  let source = r#"
    %OptimizeFunctionOnNextCall(f);
    {
      const result = f(Number.MAX_SAFE_INTEGER, 646);
      // Correct answer is 5818650718562680186: data is lost.
      if (result != 5818650718562680000) {
        throw new Error(`wrong number result: ${result}`);
      }
    }
  "#;
  eval(scope, source).unwrap();
  assert_eq!(1, unsafe { FAST_CALL_COUNT });

  let source = r#"
  function g(a, b) { return func_bigint(a, b); }
  %PrepareFunctionForOptimization(g);
  g(1n, 2n);
"#;
  eval(scope, source).unwrap();
  assert_eq!(2, unsafe { SLOW_CALL_COUNT });

  let source = r#"
    %OptimizeFunctionOnNextCall(g);
    {
      const result = g(BigInt(Number.MAX_SAFE_INTEGER), 646n);
      if (result != 5818650718562680186n) {
        throw new Error(`wrong bigint result: ${result}`);
      }
    }
  "#;
  eval(scope, source).unwrap();
  assert_eq!(2, unsafe { FAST_CALL_COUNT });
}

#[test]
fn gc_callbacks() {
  let _setup_guard = setup::parallel_test();

  #[derive(Default)]
  struct GCCallbackState {
    prologue_calls: u64,
    epilogue_calls: u64,
  }

  extern "C" fn prologue(
    _isolate: v8::UnsafeRawIsolatePtr,
    _type: v8::GCType,
    _flags: v8::GCCallbackFlags,
    data: *mut c_void,
  ) {
    let state = unsafe { &mut *(data as *mut GCCallbackState) };
    state.prologue_calls += 1;
  }

  extern "C" fn epilogue(
    _isolate: v8::UnsafeRawIsolatePtr,
    _type: v8::GCType,
    _flags: v8::GCCallbackFlags,
    data: *mut c_void,
  ) {
    let state = unsafe { &mut *(data as *mut GCCallbackState) };
    state.epilogue_calls += 1;
  }

  let mut state = GCCallbackState::default();
  let state_ptr = &mut state as *mut _ as *mut c_void;
  let isolate = &mut v8::Isolate::new(Default::default());
  isolate.add_gc_prologue_callback(prologue, state_ptr, v8::GCType::kGCTypeAll);
  isolate.add_gc_epilogue_callback(epilogue, state_ptr, v8::GCType::kGCTypeAll);

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    scope
      .request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
    assert_eq!(state.prologue_calls, 1);
    assert_eq!(state.prologue_calls, state.epilogue_calls);
  }

  isolate.remove_gc_prologue_callback(prologue, state_ptr);
  isolate.remove_gc_epilogue_callback(epilogue, state_ptr);
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    scope
      .request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
    assert_eq!(state.prologue_calls, 1);
    assert_eq!(state.prologue_calls, state.epilogue_calls);
  }
}

#[test]
fn test_fast_calls_pointer() {
  static WHO: AtomicUsize = AtomicUsize::new(0);

  fn fast_fn(_recv: v8::Local<v8::Object>, data: *mut c_void) -> *mut c_void {
    // Assert before re-assigning WHO, as the reassignment will change the reference.
    assert!(std::ptr::eq(data, WHO.as_ptr() as _));
    WHO.store(2, Ordering::Relaxed);
    std::ptr::null_mut()
  }

  const FAST_TEST: fast_api::CFunction = fast_api::CFunction::new(
    fast_fn as _,
    &fast_api::CFunctionInfo::new(
      fast_api::Type::Pointer.as_info(),
      &[
        fast_api::Type::V8Value.as_info(),
        fast_api::Type::Pointer.as_info(),
      ],
      fast_api::Int64Representation::Number,
    ),
  );

  fn slow_fn(
    scope: &mut v8::PinScope,
    _: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    WHO.store(1, Ordering::Relaxed);
    rv.set(v8::External::new(scope, WHO.as_ptr() as _).into());
  }

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let global = context.global(scope);

  let template =
    v8::FunctionTemplate::builder(slow_fn).build_fast(scope, &[FAST_TEST]);

  let name = v8::String::new(scope, "func").unwrap();
  let value = template.get_function(scope).unwrap();
  global.set(scope, name.into(), value.into()).unwrap();
  let source = r#"
  function f(data) {
    return func(data);
  }
  %PrepareFunctionForOptimization(f);
  const external = f(null);
  if (
    typeof external !== "object" || external === null ||
    Object.keys(external).length > 0 || Object.getPrototypeOf(external) !== null
  ) {
    throw new Error(
      "External pointer object should be an empty object with no properties and no prototype",
    );
  }
"#;
  eval(scope, source).unwrap();
  assert_eq!(1, WHO.load(Ordering::Relaxed));

  let source = r#"
    %OptimizeFunctionOnNextCall(f);
    const external_fast = f(external);
    if (external_fast !== null) {
      throw new Error("Null pointer external should be JS null");
    }
  "#;
  eval(scope, source).unwrap();
  assert_eq!(2, WHO.load(Ordering::Relaxed));
}

#[test]
fn object_define_property() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let mut desc = v8::PropertyDescriptor::new();
    desc.set_configurable(true);
    desc.set_enumerable(false);

    let name = v8::String::new(scope, "g").unwrap();
    context
      .global(scope)
      .define_property(scope, name.into(), &desc);
    let source = r#"
      {
        const d = Object.getOwnPropertyDescriptor(globalThis, "g");
        [d.configurable, d.enumerable, d.writable].toString()
      }
    "#;
    let actual = eval(scope, source).unwrap();
    let expected = v8::String::new(scope, "true,false,false").unwrap();
    assert!(expected.strict_equals(actual));
  }

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let mut desc = v8::PropertyDescriptor::new_from_value_writable(
      v8::Integer::new(scope, 42).into(),
      true,
    );
    desc.set_configurable(true);
    desc.set_enumerable(false);

    let name = v8::String::new(scope, "g").unwrap();
    context
      .global(scope)
      .define_property(scope, name.into(), &desc);
    let source = r#"
      {
        const d = Object.getOwnPropertyDescriptor(globalThis, "g");
        [d.configurable, d.enumerable, d.writable].toString()
      }
    "#;
    let actual = eval(scope, source).unwrap();
    let expected = v8::String::new(scope, "true,false,true").unwrap();
    assert!(expected.strict_equals(actual));
  }

  {
    v8::scope!(let scope, isolate);

    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let mut desc = v8::PropertyDescriptor::new_from_value(
      v8::Integer::new(scope, 42).into(),
    );
    desc.set_configurable(true);
    desc.set_enumerable(false);

    let name = v8::String::new(scope, "g").unwrap();
    context
      .global(scope)
      .define_property(scope, name.into(), &desc);
    let source = r#"
      {
        const d = Object.getOwnPropertyDescriptor(globalThis, "g");
        [d.configurable, d.enumerable, d.writable].toString()
      }
    "#;
    let actual = eval(scope, source).unwrap();
    let expected = v8::String::new(scope, "true,false,false").unwrap();
    assert!(expected.strict_equals(actual));
  }
}

// Regression test for https://github.com/denoland/deno/issues/19021
#[test]
fn bubbling_up_exception() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  fn boom_fn(
    scope: &mut v8::PinScope,
    _args: v8::FunctionCallbackArguments,
    _retval: v8::ReturnValue<v8::Value>,
  ) {
    let msg = v8::String::new(scope, "boom").unwrap();
    let exception = v8::Exception::type_error(scope, msg);
    scope.throw_exception(exception);
  }

  let global_proxy = scope.get_current_context().global(scope);
  let identifier = v8::String::new(scope, "boom").unwrap();
  let value = v8::FunctionTemplate::new(scope, boom_fn)
    .get_function(scope)
    .unwrap();
  global_proxy.set(scope, identifier.into(), value.into());

  let code = r#"
try {
    boom()
} catch (e) {
    //
}
"#;

  let source = v8::String::new(scope, code).unwrap();
  let script = v8::Script::compile(scope, source, None).unwrap();

  v8::tc_scope!(let scope, scope);

  let _result = script.run(scope);
  // This fails in debug build, but passes in release build.
  assert!(!scope.has_caught());
  assert!(scope.exception().is_none());
}

// Regression test for https://github.com/denoland/deno/issues/19021
#[test]
fn bubbling_up_exception_in_function_call() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  fn boom_fn(
    scope: &mut v8::PinScope,
    _args: v8::FunctionCallbackArguments,
    _retval: v8::ReturnValue<v8::Value>,
  ) {
    let msg = v8::String::new(scope, "boom").unwrap();
    let exception = v8::Exception::type_error(scope, msg);
    scope.throw_exception(exception);
  }

  let global_proxy = scope.get_current_context().global(scope);
  let identifier = v8::String::new(scope, "boom").unwrap();
  let value = v8::FunctionTemplate::new(scope, boom_fn)
    .get_function(scope)
    .unwrap();
  global_proxy.set(scope, identifier.into(), value.into());

  let code = r#"
(function () {
  return function callBoom() {
    try {
        boom()
    } catch (e) {
        //
    }
  }
})();
"#;

  let source = v8::String::new(scope, code).unwrap();
  let script = v8::Script::compile(scope, source, None).unwrap();

  v8::tc_scope!(let scope, scope);

  let call_boom_fn_val = script.run(scope).unwrap();
  let call_boom_fn =
    v8::Local::<v8::Function>::try_from(call_boom_fn_val).unwrap();

  let scope = std::pin::pin!(v8::TryCatch::new(scope));
  let scope = scope.init();

  let this = v8::undefined(&*scope);
  let result = call_boom_fn.call(&scope, this.into(), &[]).unwrap();
  assert!(result.is_undefined());
  // This fails in debug build, but passes in release build.
  assert!(!scope.has_caught());
  assert!(scope.exception().is_none());
}

// Regression test for https://github.com/denoland/rusty_v8/issues/1226
#[test]
fn exception_thrown_but_continues_execution() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

  fn call_object_property<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<v8::Value>,
    property: &str,
  ) -> Option<v8::Local<'s, v8::Value>> {
    let object: v8::Local<v8::Object> = value.try_into().unwrap();
    let ident = v8::String::new(scope, property).unwrap().into();
    let prop = object.get(scope, ident).unwrap();
    let func: v8::Local<v8::Function> = prop.try_into().unwrap();
    let recv = scope.get_current_context().global(scope).into();

    func.call(scope, recv, &[])
  }

  fn print_fn(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    _retval: v8::ReturnValue<v8::Value>,
  ) {
    let local_arg = args.get(0);
    CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    let print_str = if local_arg.is_string() {
      local_arg.to_rust_string_lossy(scope)
    } else if local_arg.is_object() {
      let obj_repr = call_object_property(scope, local_arg, "repr");
      if obj_repr.is_none() {
        return;
      }
      "[".to_owned() + &obj_repr.unwrap().to_rust_string_lossy(scope) + "]"
    } else {
      "Unknown type".to_owned()
    };
    println!("{print_str}");
  }

  let global_proxy = scope.get_current_context().global(scope);
  let identifier = v8::String::new(scope, "print").unwrap();
  let value = v8::FunctionTemplate::new(scope, print_fn)
    .get_function(scope)
    .unwrap();
  global_proxy.set(scope, identifier.into(), value.into());

  let code = r#"
  let object_with_ok_repr = {
      repr: function() { return "object_with_ok_repr"; }
  };
  print(object_with_ok_repr);
  let object_with_broken_repr = {
      repr: function() { boom }
  };
  print(object_with_broken_repr);
  print("this should not be reachable");
  "#;

  let source = v8::String::new(scope, code).unwrap();
  let script = v8::Script::compile(scope, source, None).unwrap();

  v8::tc_scope!(let scope, scope);

  let _result = script.run(scope);
  assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 2);
}

#[test]
fn disallow_javascript_execution_scope() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let mut scope = v8::ContextScope::new(&mut scope, context);

  // We can run JS before the scope begins.
  assert_eq!(
    eval(&mut scope, "42").unwrap().uint32_value(&scope),
    Some(42)
  );

  {
    v8::tc_scope!(let try_catch, &mut scope);

    {
      let scope = pin!(v8::DisallowJavascriptExecutionScope::new(
        try_catch,
        v8::OnFailure::ThrowOnFailure,
      ));
      let scope = &mut scope.init();
      assert!(eval(scope, "42").is_none());
    }
    assert!(try_catch.has_caught());
    try_catch.reset();
  }

  // And we can run JS after the scope ends.
  assert_eq!(
    eval(&mut scope, "42").unwrap().uint32_value(&scope),
    Some(42)
  );
}

// TODO: Test DisallowJavascriptExecutionScope with OnFailure::CrashOnFailure
// and OnFailure::DumpOnFailure. #[should_panic] obviously doesn't work on
// those.

#[test]
fn allow_javascript_execution_scope() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let mut scope = v8::ContextScope::new(&mut scope, context);

  let disallow_scope = pin!(v8::DisallowJavascriptExecutionScope::new(
    &mut scope,
    v8::OnFailure::CrashOnFailure,
  ));
  let mut disallow_scope = disallow_scope.init();
  let allow_scope =
    pin!(v8::AllowJavascriptExecutionScope::new(&mut disallow_scope));
  let mut allow_scope = allow_scope.init();
  assert_eq!(
    eval(&mut allow_scope, "42")
      .unwrap()
      .uint32_value(&allow_scope),
    Some(42)
  );
}

#[test]
fn allow_scope_in_read_host_object() {
  // The scope that is passed to ValueDeserializerImpl::read_host_object is
  // internally a DisallowJavascriptExecutionScope, so an allow scope must be
  // created in order to run JS code in that callback.
  struct Serializer;
  impl v8::ValueSerializerImpl for Serializer {
    fn write_host_object<'s>(
      &self,
      _scope: &mut v8::PinScope<'s, '_>,
      _object: v8::Local<'s, v8::Object>,
      _value_serializer: &dyn v8::ValueSerializerHelper,
    ) -> Option<bool> {
      // Doesn't look at the object or writes anything.
      Some(true)
    }

    fn throw_data_clone_error<'s>(
      &self,
      _scope: &mut v8::PinScope<'s, '_>,
      _message: v8::Local<'s, v8::String>,
    ) {
      todo!()
    }
  }

  struct Deserializer;
  impl v8::ValueDeserializerImpl for Deserializer {
    fn read_host_object<'s>(
      &self,
      scope: &mut v8::PinScope<'s, '_>,
      _value_deserializer: &dyn v8::ValueDeserializerHelper,
    ) -> Option<v8::Local<'s, v8::Object>> {
      let scope = pin!(v8::AllowJavascriptExecutionScope::new(scope));
      let scope = &mut scope.init();
      let value = eval(scope, "{}").unwrap();
      let object = v8::Local::<v8::Object>::try_from(value).unwrap();
      Some(object)
    }
  }

  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = v8::ContextScope::new(&mut scope, context);

  let serialized = {
    let serializer = v8::ValueSerializer::new(&scope, Box::new(Serializer));
    serializer
      .write_value(context, v8::Object::new(&scope).into())
      .unwrap();
    serializer.release()
  };

  let deserializer =
    v8::ValueDeserializer::new(&scope, Box::new(Deserializer), &serialized);
  let value = deserializer.read_value(context).unwrap();
  assert!(value.is_object());
}

#[test]
fn microtask_queue() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());

  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());

  let queue = context.get_microtask_queue().unwrap();
  let mut scope = v8::ContextScope::new(&mut scope, context);

  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
  let function = v8::Function::new(
    &mut scope,
    |_: &mut v8::PinScope,
     _: v8::FunctionCallbackArguments,
     _: v8::ReturnValue<v8::Value>| {
      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    },
  )
  .unwrap();

  queue.enqueue_microtask(&mut scope, function);
  // Flushes the microtasks queue.
  let _ = eval(&mut scope, "").unwrap();

  assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
}

#[test]
fn microtask_queue_new() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());

  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let queue =
    v8::MicrotaskQueue::new(&mut scope, v8::MicrotasksPolicy::Explicit);

  let context = v8::Context::new(&scope, Default::default());

  context.set_microtask_queue(queue.as_ref());
  assert!(std::ptr::eq(
    context.get_microtask_queue().unwrap(),
    queue.as_ref()
  ));

  let mut scope = v8::ContextScope::new(&mut scope, context);
  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
  CALL_COUNT.store(0, Ordering::SeqCst);
  let function = v8::Function::new(
    &mut scope,
    |_: &mut v8::PinScope,
     _: v8::FunctionCallbackArguments,
     _: v8::ReturnValue<v8::Value>| {
      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
    },
  )
  .unwrap();
  queue.enqueue_microtask(&mut scope, function);

  // The associated context keeps the queue alive after its Rust-side root is
  // released and cppgc runs.
  drop(queue);
  scope.request_garbage_collection_for_testing(v8::GarbageCollectionType::Full);
  context
    .get_microtask_queue()
    .unwrap()
    .perform_checkpoint(&mut scope);
  assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
}

#[test]
fn context_detach_global_reuses_global_object() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());

  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let scope = scope.init();
  let global_template = v8::ObjectTemplate::new(&scope);
  let context = v8::Context::new(
    &scope,
    v8::ContextOptions {
      global_template: Some(global_template),
      ..Default::default()
    },
  );
  let global_object = context.global(&scope);

  context.detach_global();
  let reused_context = v8::Context::new(
    &scope,
    v8::ContextOptions {
      global_template: Some(global_template),
      global_object: Some(global_object.into()),
      ..Default::default()
    },
  );

  assert_eq!(global_object, reused_context.global(&scope));
}

#[test]
#[should_panic(
  expected = "cannot set a microtask queue on a context whose global object has been detached"
)]
fn context_set_microtask_queue_panics_after_detach() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());

  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let queue =
    v8::MicrotaskQueue::new(&mut scope, v8::MicrotasksPolicy::Explicit);
  let context = v8::Context::new(&scope, Default::default());

  context.detach_global();
  context.set_microtask_queue(queue.as_ref());
}

#[test]
fn context_detach_global_cancels_its_microtasks() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());

  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let queue =
    v8::MicrotaskQueue::new(&mut scope, v8::MicrotasksPolicy::Explicit);

  let detached_context = v8::Context::new(&scope, Default::default());
  detached_context.set_microtask_queue(queue.as_ref());
  let active_context = v8::Context::new(&scope, Default::default());
  active_context.set_microtask_queue(queue.as_ref());

  static DETACHED_CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
  static ACTIVE_CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
  DETACHED_CALL_COUNT.store(0, Ordering::SeqCst);
  ACTIVE_CALL_COUNT.store(0, Ordering::SeqCst);

  {
    let mut context_scope = v8::ContextScope::new(&mut scope, detached_context);
    let task = v8::Function::new(
      &mut context_scope,
      |_: &mut v8::PinScope,
       _: v8::FunctionCallbackArguments,
       _: v8::ReturnValue<v8::Value>| {
        DETACHED_CALL_COUNT.fetch_add(1, Ordering::SeqCst);
      },
    )
    .unwrap();
    queue.enqueue_microtask(&mut context_scope, task);
  }
  let active_task = {
    let mut context_scope = v8::ContextScope::new(&mut scope, active_context);
    let task = v8::Function::new(
      &mut context_scope,
      |_: &mut v8::PinScope,
       _: v8::FunctionCallbackArguments,
       _: v8::ReturnValue<v8::Value>| {
        ACTIVE_CALL_COUNT.fetch_add(1, Ordering::SeqCst);
      },
    )
    .unwrap();
    queue.enqueue_microtask(&mut context_scope, task);
    task
  };

  detached_context.detach_global();
  assert!(detached_context.get_microtask_queue().is_none());
  {
    let mut context_scope = v8::ContextScope::new(&mut scope, active_context);
    queue.perform_checkpoint(&mut context_scope);
  }

  assert_eq!(DETACHED_CALL_COUNT.load(Ordering::SeqCst), 0);
  assert_eq!(ACTIVE_CALL_COUNT.load(Ordering::SeqCst), 1);

  {
    let mut context_scope = v8::ContextScope::new(&mut scope, active_context);
    queue.enqueue_microtask(&mut context_scope, active_task);
    queue.perform_checkpoint(&mut context_scope);
  }
  assert_eq!(DETACHED_CALL_COUNT.load(Ordering::SeqCst), 0);
  assert_eq!(ACTIVE_CALL_COUNT.load(Ordering::SeqCst), 2);
}

#[test]
fn clear_slots_annex_uninitialized() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());

  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let scope = scope.init();

  let context = v8::Context::new(&scope, Default::default());

  let r = 0;
  // This would increase slot count without initializing the annex.
  unsafe {
    context.set_aligned_pointer_in_embedder_data(1, &r as *const _ as *mut _);
  }

  // This was trying to deallocate a garbage value when the annex was not
  // initialized.
  context.clear_all_slots();
}

#[test]
fn string_concat() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let left = v8::String::new(scope, "hello").unwrap();
  let right = v8::String::new(scope, " world").unwrap();
  let result = v8::String::concat(scope, left, right).unwrap();
  assert_eq!(result.to_rust_string_lossy(scope), "hello world");

  // Concat with empty string.
  let empty = v8::String::empty(scope);
  let result2 = v8::String::concat(scope, left, empty).unwrap();
  assert_eq!(result2.to_rust_string_lossy(scope), "hello");
}

#[test]
fn string_valueview() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  {
    let one_byte = v8::String::new_from_one_byte(
      scope,
      &[1, 2, 3],
      v8::NewStringType::Normal,
    )
    .unwrap();
    let view = v8::ValueView::new(scope, one_byte);
    assert_eq!(view.data(), v8::ValueViewData::OneByte(&[1, 2, 3]));
  }

  {
    let two_byte = v8::String::new_from_two_byte(
      scope,
      &[1, 0x1FF, 3],
      v8::NewStringType::Normal,
    )
    .unwrap();
    let view = v8::ValueView::new(scope, two_byte);
    assert_eq!(view.data(), v8::ValueViewData::TwoByte(&[1, 0x1FF, 3]));
  }

  // Empty strings: `data()` reports the actual `is_one_byte_` encoding for the
  // zero-length case, not a hardcoded variant. V8 canonicalizes every empty
  // string (including one built from two-byte data) to the one-byte empty
  // string, so both report `OneByte`.
  {
    let empty_one_byte =
      v8::String::new_from_one_byte(scope, &[], v8::NewStringType::Normal)
        .unwrap();
    let view = v8::ValueView::new(scope, empty_one_byte);
    assert_eq!(view.data(), v8::ValueViewData::OneByte(&[]));
  }
  {
    let empty_two_byte =
      v8::String::new_from_two_byte(scope, &[], v8::NewStringType::Normal)
        .unwrap();
    let view = v8::ValueView::new(scope, empty_two_byte);
    assert_eq!(view.data(), v8::ValueViewData::OneByte(&[]));
  }
}

#[test]
fn string_valueview_as_str() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  // ASCII string: as_str returns Some
  {
    let s = v8::String::new(scope, "hello world").unwrap();
    let view = v8::ValueView::new(scope, s);
    assert_eq!(view.as_str(), Some("hello world"));
  }

  // Empty string: as_str returns Some("")
  {
    let s = v8::String::empty(scope);
    let view = v8::ValueView::new(scope, s);
    assert_eq!(view.as_str(), Some(""));
  }

  // Latin-1 non-ASCII: as_str returns None
  {
    let s = v8::String::new_from_one_byte(
      scope,
      &[0xC0, 0xE9, 0xF1],
      v8::NewStringType::Normal,
    )
    .unwrap();
    let view = v8::ValueView::new(scope, s);
    assert_eq!(view.as_str(), None);
  }

  // Two-byte string: as_str returns None
  {
    let s = v8::String::new_from_two_byte(
      scope,
      &[0x4F60, 0x597D],
      v8::NewStringType::Normal,
    )
    .unwrap();
    let view = v8::ValueView::new(scope, s);
    assert_eq!(view.as_str(), None);
  }
}

#[test]
fn string_valueview_to_cow_lossy() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  // ASCII: zero-copy Borrowed
  {
    let s = v8::String::new(scope, "hello").unwrap();
    let view = v8::ValueView::new(scope, s);
    let cow = view.to_cow_lossy();
    assert!(matches!(cow, std::borrow::Cow::Borrowed(_)));
    assert_eq!(&*cow, "hello");
  }

  // Latin-1 non-ASCII: Owned with correct transcoding
  {
    let s = v8::String::new_from_one_byte(
      scope,
      &[0xC0, 0xE9],
      v8::NewStringType::Normal,
    )
    .unwrap();
    let view = v8::ValueView::new(scope, s);
    let cow = view.to_cow_lossy();
    assert!(matches!(cow, std::borrow::Cow::Owned(_)));
    assert_eq!(&*cow, "\u{00C0}\u{00E9}");
  }

  // Two-byte: Owned
  {
    let s = v8::String::new_from_two_byte(
      scope,
      &[0x4F60, 0x597D],
      v8::NewStringType::Normal,
    )
    .unwrap();
    let view = v8::ValueView::new(scope, s);
    let cow = view.to_cow_lossy();
    assert!(matches!(cow, std::borrow::Cow::Owned(_)));
    assert_eq!(&*cow, "你好");
  }
}

#[test]
fn to_rust_string_lossy_wtf16_simd_path() {
  // Exercises the >= WTF16_SIMD_THRESHOLD single-pass conversion path (the
  // existing two-byte tests use short strings that take the scalar fallback).
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  // Long valid two-byte string -> single-pass simdutf conversion.
  let units: Vec<u16> = std::iter::repeat_n(0x4E16, 64).collect(); // 世
  let s =
    v8::String::new_from_two_byte(scope, &units, v8::NewStringType::Normal)
      .unwrap();
  assert_eq!(s.to_rust_string_lossy(scope), "世".repeat(64));

  // Long string with an unpaired surrogate -> single-pass reports an error and
  // we fall back to the scalar loop, which substitutes U+FFFD.
  let mut units2: Vec<u16> = std::iter::repeat_n(0x4E16, 32).collect();
  units2[10] = 0xD800; // lone high surrogate
  let s2 =
    v8::String::new_from_two_byte(scope, &units2, v8::NewStringType::Normal)
      .unwrap();
  let expected: String = (0..32)
    .map(|i| if i == 10 { '\u{FFFD}' } else { '世' })
    .collect();
  assert_eq!(s2.to_rust_string_lossy(scope), expected);
}

#[test]
fn string_write_utf8_into() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  let mut buf = String::new();

  // ASCII string
  {
    let s = v8::String::new(scope, "hello world").unwrap();
    s.write_utf8_into(scope, &mut buf);
    assert_eq!(buf, "hello world");
  }

  // Buffer reuse: allocation should be reused
  {
    let ptr_before = buf.as_ptr();
    let s = v8::String::new(scope, "hi").unwrap();
    s.write_utf8_into(scope, &mut buf);
    assert_eq!(buf, "hi");
    assert_eq!(buf.as_ptr(), ptr_before);
  }

  // Empty string
  {
    let s = v8::String::empty(scope);
    s.write_utf8_into(scope, &mut buf);
    assert_eq!(buf, "");
  }

  // Unicode string
  {
    let s = v8::String::new(scope, "café ☕").unwrap();
    s.write_utf8_into(scope, &mut buf);
    assert_eq!(buf, "café ☕");
  }

  // Long one-byte strings exercise the simdutf ASCII-detection path.
  {
    let long_ascii = "a".repeat(200);
    let s = v8::String::new(scope, &long_ascii).unwrap();
    s.write_utf8_into(scope, &mut buf);
    assert_eq!(buf, long_ascii);
  }
  {
    let long_latin1 = "\u{00e9}".repeat(200);
    let s = v8::String::new(scope, &long_latin1).unwrap();
    s.write_utf8_into(scope, &mut buf);
    assert_eq!(buf, long_latin1);
  }
}

#[test]
fn latin1_to_utf8() {
  // Pure ASCII
  let input = b"hello world";
  let mut output = vec![0u8; input.len() * 2];
  let written = unsafe {
    v8::latin1_to_utf8(input.len(), input.as_ptr(), output.as_mut_ptr())
  };
  assert_eq!(&output[..written], b"hello world");

  // Latin-1 with non-ASCII: À = 0xC0, é = 0xE9
  let input = &[0xC0u8, 0xE9];
  let mut output = vec![0u8; input.len() * 2];
  let written = unsafe {
    v8::latin1_to_utf8(input.len(), input.as_ptr(), output.as_mut_ptr())
  };
  let s = std::str::from_utf8(&output[..written]).unwrap();
  assert_eq!(s, "\u{00C0}\u{00E9}");

  // Mixed ASCII and Latin-1 (exercises the 8-byte SIMD path)
  let input = b"ABCDEFGH\xC0\xE9";
  let mut output = vec![0u8; input.len() * 2];
  let written = unsafe {
    v8::latin1_to_utf8(input.len(), input.as_ptr(), output.as_mut_ptr())
  };
  let s = std::str::from_utf8(&output[..written]).unwrap();
  assert_eq!(s, "ABCDEFGH\u{00C0}\u{00E9}");

  // Empty
  let mut output = vec![0u8; 4];
  let written =
    unsafe { v8::latin1_to_utf8(0, [].as_ptr(), output.as_mut_ptr()) };
  assert_eq!(written, 0);
}

#[test]
fn host_defined_options() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  let test = v8::Function::new(
    scope,
    |scope: &mut v8::PinScope,
     _: v8::FunctionCallbackArguments,
     _: v8::ReturnValue| {
      let host_defined_options = unsafe {
        v8::Local::<v8::PrimitiveArray>::cast_unchecked(
          scope.get_current_host_defined_options().unwrap(),
        )
      };
      let val = host_defined_options.get(scope, 0);
      assert_eq!(val, v8::Number::new(scope, 42.5));
    },
  )
  .unwrap();
  let key = v8::String::new(scope, "test").unwrap();
  context
    .global(scope)
    .set(scope, key.into(), test.into())
    .unwrap();

  let resource_name = v8::String::new(scope, "file.js").unwrap();
  let host_defined_options = v8::PrimitiveArray::new(scope, 1);
  let value = v8::Number::new(scope, 42.5);
  host_defined_options.set(scope, 0, value.into());
  let origin = v8::ScriptOrigin::new(
    scope,
    resource_name.into(),
    0,
    0,
    false,
    0,
    None,
    false,
    false,
    false,
    Some(host_defined_options.into()),
  );
  let code = v8::String::new(scope, "test()").unwrap();
  let mut source = v8::script_compiler::Source::new(code, Some(&origin));
  let script = v8::script_compiler::compile(
    scope,
    &mut source,
    v8::script_compiler::CompileOptions::EagerCompile,
    v8::script_compiler::NoCacheReason::NoReason,
  )
  .unwrap();
  script.run(scope).unwrap();
}

#[test]
fn use_counter_callback() {
  static COUNT: AtomicUsize = AtomicUsize::new(0);

  extern "C" fn callback(
    _isolate: &mut v8::Isolate,
    feature: v8::UseCounterFeature,
  ) {
    if feature == v8::UseCounterFeature::kStrictMode {
      COUNT.fetch_add(1, Ordering::Relaxed);
    }
  }

  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  isolate.set_use_counter_callback(callback);
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  eval(scope, "'use strict'; 1 + 1");

  assert_eq!(COUNT.load(Ordering::Relaxed), 1);
}

#[test]
fn code_generation_from_strings_callback() {
  static CODEGEN_ALLOWED: AtomicBool = AtomicBool::new(false);
  static MODIFY_SOURCE: AtomicBool = AtomicBool::new(false);
  static COUNT: AtomicUsize = AtomicUsize::new(0);

  fn callback<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    source: v8::Local<'s, v8::Value>,
    is_code_like: bool,
  ) -> v8::ModifyCodeGenerationFromStringsResult<'s> {
    COUNT.fetch_add(1, Ordering::Relaxed);
    assert!(!is_code_like);
    assert_eq!(source.to_rust_string_lossy(scope), "1 + 1");
    let modified_source = if MODIFY_SOURCE.load(Ordering::Relaxed) {
      Some(v8::String::new(scope, "40 + 2").unwrap())
    } else {
      None
    };
    v8::ModifyCodeGenerationFromStringsResult {
      codegen_allowed: CODEGEN_ALLOWED.load(Ordering::Relaxed),
      modified_source,
    }
  }

  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  isolate.set_modify_code_generation_from_strings_callback(callback);
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  // Must be set to false, otherwise code generation is unconditionally allowed
  // and the callback is never consulted.
  context.set_allow_generation_from_strings(false);

  let scope = &mut v8::ContextScope::new(&mut scope, context);

  // Code generation should be disallowed.
  {
    let tc = pin!(v8::TryCatch::new(scope));
    let tc = &mut tc.init();
    eval(tc, "eval('1 + 1')");
    assert_eq!(
      tc.message().unwrap().get(tc).to_rust_string_lossy(tc),
      "Uncaught EvalError: Code generation from strings disallowed for this context"
    );
    assert_eq!(COUNT.load(Ordering::Relaxed), 1);
  }

  // Enable code generation.
  CODEGEN_ALLOWED.store(true, Ordering::Relaxed);
  let result: Option<v8::Local<'_, v8::Value>> = eval(scope, "eval('1 + 1')");
  assert_eq!(result.unwrap().number_value(scope).unwrap(), 2.0);
  assert_eq!(COUNT.load(Ordering::Relaxed), 2);

  // Replace the source that is about to be compiled.
  MODIFY_SOURCE.store(true, Ordering::Relaxed);
  let result: Option<v8::Local<'_, v8::Value>> = eval(scope, "eval('1 + 1')");
  assert_eq!(result.unwrap().number_value(scope).unwrap(), 42.0);
  assert_eq!(COUNT.load(Ordering::Relaxed), 3);

  // `modified_source` is only considered when `codegen_allowed` is true, so
  // blocking still wins even though the callback hands back a replacement.
  CODEGEN_ALLOWED.store(false, Ordering::Relaxed);
  {
    let tc = pin!(v8::TryCatch::new(scope));
    let tc = &mut tc.init();
    eval(tc, "eval('1 + 1')");
    assert_eq!(
      tc.message().unwrap().get(tc).to_rust_string_lossy(tc),
      "Uncaught EvalError: Code generation from strings disallowed for this context"
    );
    assert_eq!(COUNT.load(Ordering::Relaxed), 4);
  }
}

#[test]
fn code_generation_from_strings_callback_non_string_source() {
  static COUNT: AtomicUsize = AtomicUsize::new(0);

  fn callback<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    source: v8::Local<'s, v8::Value>,
    is_code_like: bool,
  ) -> v8::ModifyCodeGenerationFromStringsResult<'s> {
    COUNT.fetch_add(1, Ordering::Relaxed);
    // `is_code_like` is only true for objects marked via
    // `v8::ObjectTemplate::SetCodeLike()`, which rusty_v8 doesn't expose.
    assert!(!is_code_like);
    assert!(!source.is_string());
    v8::ModifyCodeGenerationFromStringsResult {
      codegen_allowed: true,
      modified_source: Some(v8::String::new(scope, "40 + 2").unwrap()),
    }
  }

  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  isolate.set_modify_code_generation_from_strings_callback(callback);
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  // Note that code generation from strings is left *enabled* here. V8 still
  // consults the callback, because the source is not a string, and the
  // callback is what turns it into something compilable.
  let result: Option<v8::Local<'_, v8::Value>> = eval(scope, "eval({})");
  assert_eq!(result.unwrap().number_value(scope).unwrap(), 42.0);
  assert_eq!(COUNT.load(Ordering::Relaxed), 1);
}

#[test]
fn test_eternals() {
  let _setup_guard = setup::parallel_test();
  let eternal1 = v8::Eternal::empty();

  {
    let mut isolate = v8::Isolate::new(Default::default());
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let scope = scope.init();

    let str1 = v8::String::new(&scope, "hello").unwrap();

    assert!(eternal1.is_empty());
    assert!(eternal1.get(&scope).is_none());
    eternal1.set(&scope, str1);
    assert!(!eternal1.is_empty());

    let str1_get = eternal1.get(&scope).unwrap();
    assert_eq!(str1, str1_get);

    eternal1.clear();
    assert!(eternal1.is_empty());
    assert!(eternal1.get(&scope).is_none());
  }

  // Try all 'standalone' methods after isolate has dropped.
  assert!(eternal1.is_empty());
  eternal1.clear();
}

#[test]
fn test_regexp() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  let pattern = v8::String::new(scope, "ab+c").unwrap();
  let regexp =
    v8::RegExp::new(scope, pattern, v8::RegExpCreationFlags::empty()).unwrap();
  assert_eq!(regexp.get_source(scope).to_rust_string_lossy(scope), "ab+c");

  let subject = v8::String::new(scope, "abbbc").unwrap();
  let result = regexp.exec(scope, subject).unwrap();

  let full = result.get_index(scope, 0).unwrap();
  assert_eq!(full.to_rust_string_lossy(scope), "abbbc");

  let index_key = v8::String::new(scope, "index").unwrap();
  let index = result.get(scope, index_key.into()).unwrap();
  assert_eq!(index.number_value(scope).unwrap(), 0.0);

  let input_key = v8::String::new(scope, "input").unwrap();
  let input = result.get(scope, input_key.into()).unwrap();
  assert_eq!(input.to_rust_string_lossy(scope), "abbbc");

  let groups_key = v8::String::new(scope, "groups").unwrap();
  let groups = result.get(scope, groups_key.into()).unwrap();
  assert!(groups.is_undefined());
}

#[test]
fn test_regexp_backtrack_limit() {
  let _setup_guard = setup::parallel_test();

  let mut isolate = v8::Isolate::new(Default::default());
  let scope = pin!(v8::HandleScope::new(&mut isolate));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);

  // A pattern that backtracks catastrophically, and a subject that does match
  // it, but only after the leading run of "a"s has been explored exhaustively:
  // the "!" forces roughly 2^20 backtracks before the engine gives up on
  // position 0 and goes on to find "aaaab" further along.
  //
  // This makes the two cases below differ in their *result*, not just in how
  // long they take: without a limit the subject matches, and with a limit far
  // below the required number of backtracks it does not.
  let pattern = v8::String::new(scope, "(a*)*b").unwrap();
  let subject_src = format!("{}!aaaab", "a".repeat(20));
  let subject = v8::String::new(scope, &subject_src).unwrap();

  // Without a limit, the engine spends all the backtracks it needs and finds
  // the match.
  let regexp =
    v8::RegExp::new(scope, pattern, v8::RegExpCreationFlags::empty()).unwrap();
  assert_eq!(
    regexp.get_source(scope).to_rust_string_lossy(scope),
    "(a*)*b"
  );
  let matched = regexp
    .exec(scope, subject)
    .is_some_and(|result| !result.is_null());
  assert!(matched, "unlimited regexp should match {subject_src:?}");

  // With a very low backtrack limit the budget is exhausted long before the
  // match is reached, and a match failure is returned instead. A failed match
  // is reported as a null result rather than an empty handle.
  let limited = v8::RegExp::new_with_backtrack_limit(
    scope,
    pattern,
    v8::RegExpCreationFlags::empty(),
    10,
  )
  .unwrap();
  assert_eq!(
    limited.get_source(scope).to_rust_string_lossy(scope),
    "(a*)*b"
  );
  let matched = limited
    .exec(scope, subject)
    .is_some_and(|result| !result.is_null());
  assert!(
    !matched,
    "backtrack limit should have forced a match failure"
  );

  // A subject that matches without exceeding the limit is still matched.
  let easy = v8::String::new(scope, "ab").unwrap();
  let matched = limited
    .exec(scope, easy)
    .is_some_and(|result| !result.is_null());
  assert!(matched);

  // The largest limit V8 accepts is accepted, i.e. the bound is not off by
  // one. The limit is high enough that the easy subject still matches.
  let at_max = v8::RegExp::new_with_backtrack_limit(
    scope,
    pattern,
    v8::RegExpCreationFlags::empty(),
    v8::RegExp::max_backtrack_limit(),
  )
  .unwrap();
  let matched = at_max
    .exec(scope, easy)
    .is_some_and(|result| !result.is_null());
  assert!(matched);
}

// Zero is V8's kNoBacktrackLimit sentinel, and NewWithBacktrackLimit ApiChecks
// against it — which aborts the process rather than returning an empty handle,
// even in release builds. The binding rejects it first.
#[test]
#[should_panic(expected = "backtrack_limit must not be zero")]
fn test_regexp_backtrack_limit_zero_panics() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let pattern = v8::String::new(scope, "a").unwrap();
  let _ = v8::RegExp::new_with_backtrack_limit(
    scope,
    pattern,
    v8::RegExpCreationFlags::empty(),
    0,
  );
}

// Likewise, V8 requires the limit to be a valid Smi and aborts otherwise. The
// Smi range depends on pointer compression, so the bound comes from V8.
#[test]
#[should_panic(expected = "exceeds the maximum")]
fn test_regexp_backtrack_limit_too_large_panics() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let max = v8::RegExp::max_backtrack_limit();
  assert!(max < u32::MAX, "max backtrack limit should leave headroom");

  let pattern = v8::String::new(scope, "a").unwrap();
  let _ = v8::RegExp::new_with_backtrack_limit(
    scope,
    pattern,
    v8::RegExpCreationFlags::empty(),
    max + 1,
  );
}

#[test]
fn crdtp_json_cbor_conversion() {
  let json = r#"{"id":1,"method":"Network.enable","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes());
  assert!(cbor.is_some());
  let cbor = cbor.unwrap();
  assert!(!cbor.is_empty());

  let json_back = v8::crdtp::cbor_to_json(&cbor);
  assert!(json_back.is_some());
  let json_back = json_back.unwrap();
  let json_str = String::from_utf8_lossy(&json_back);
  assert!(json_str.contains("Network.enable"));
  assert!(json_str.contains("\"id\":1"));
}

#[test]
fn crdtp_dispatchable_parsing() {
  let json =
    r#"{"id":42,"method":"Network.enable","params":{"maxPostDataSize":65536}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();

  let dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  assert!(dispatchable.ok());
  assert!(dispatchable.has_call_id());
  assert_eq!(dispatchable.call_id(), 42);
  assert_eq!(dispatchable.method_str(), "Network.enable");
}

#[test]
fn crdtp_dispatch_response() {
  let response = v8::crdtp::DispatchResponse::success();
  assert!(response.is_success());
  assert!(!response.is_error());
  assert!(!response.is_fall_through());

  let response = v8::crdtp::DispatchResponse::server_error("test error");
  assert!(!response.is_success());
  assert!(response.is_error());
  assert_eq!(response.message(), "test error");

  let response = v8::crdtp::DispatchResponse::invalid_params("bad params");
  assert!(response.is_error());
  assert_eq!(response.message(), "bad params");

  let response =
    v8::crdtp::DispatchResponse::method_not_found("unknown method");
  assert!(response.is_error());
  assert_eq!(response.message(), "unknown method");

  let response = v8::crdtp::DispatchResponse::fall_through();
  assert!(!response.is_success());
  assert!(!response.is_error());
  assert!(response.is_fall_through());
}

struct TestFrontendChannel {
  responses: Vec<Vec<u8>>,
  notifications: Vec<Vec<u8>>,
}

impl TestFrontendChannel {
  fn new() -> Self {
    Self {
      responses: Vec::new(),
      notifications: Vec::new(),
    }
  }
}

impl v8::crdtp::FrontendChannelImpl for TestFrontendChannel {
  fn send_protocol_response(
    &mut self,
    _call_id: i32,
    message: v8::crdtp::Serializable,
  ) {
    self.responses.push(message.to_bytes());
  }

  fn send_protocol_notification(&mut self, message: v8::crdtp::Serializable) {
    self.notifications.push(message.to_bytes());
  }

  fn flush_protocol_notifications(&mut self) {}
}

fn assert_method_not_found_response(response: &[u8], call_id: i32) {
  let json = v8::crdtp::cbor_to_json(response).unwrap();
  let json = String::from_utf8(json).unwrap();
  assert!(json.contains(&format!(r#""id":{call_id}"#)), "{json}");
  assert!(json.contains(r#""code":-32601"#), "{json}");
}

#[test]
fn crdtp_uber_dispatcher_basic() {
  let (channel_impl, state) = SharedFrontendChannel::new();
  let channel = v8::crdtp::FrontendChannel::new(Box::new(channel_impl));

  let mut dispatcher = v8::crdtp::UberDispatcher::new(&channel);

  let json = r#"{"id":1,"method":"Custom.unknownMethod","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let mut dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  assert!(dispatchable.ok());

  dispatcher.dispatch(&mut dispatchable);

  let state = state.borrow();
  assert_eq!(state.responses.len(), 1);
  assert_method_not_found_response(&state.responses[0], 1);
}

#[test]
fn crdtp_uber_dispatcher_fallthrough() {
  let (channel_impl, channel_state) = SharedFrontendChannel::new();
  let channel = v8::crdtp::FrontendChannel::new(Box::new(channel_impl));
  let mut dispatcher = v8::crdtp::UberDispatcher::new(&channel);

  type FallthroughCall = (i32, Vec<u8>, Vec<u8>, Vec<u8>);
  let callback_state = Rc::new(RefCell::new(None::<FallthroughCall>));
  let callback_state_clone = callback_state.clone();
  let json = r#"{"id":7,"method":"Custom.unknownMethod","params":{}}"#;
  let (mut dispatchable, expected_cbor) = {
    let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
    let expected_cbor = cbor.clone();
    let associated_data = b"request metadata".to_vec();
    let dispatchable = v8::crdtp::Dispatchable::new_with_fallthrough(
      &cbor,
      &associated_data,
      move |call_id, method, message, associated_data| {
        *callback_state_clone.borrow_mut() = Some((
          call_id,
          method.to_vec(),
          message.to_vec(),
          associated_data.to_vec(),
        ));
      },
    );
    (dispatchable, expected_cbor)
  };
  assert_eq!(dispatchable.associated_data(), b"request metadata");

  dispatcher.dispatch(&mut dispatchable);
  assert_eq!(dispatchable.associated_data(), b"request metadata");

  assert!(channel_state.borrow().responses.is_empty());
  let (call_id, method, message, associated_data) =
    callback_state.borrow_mut().take().unwrap();
  assert_eq!(call_id, 7);
  assert_eq!(method, b"Custom.unknownMethod");
  assert_eq!(message, expected_cbor);
  assert!(associated_data.is_empty());
}

#[test]
fn crdtp_create_error_response() {
  let response =
    v8::crdtp::DispatchResponse::server_error("something went wrong");
  let serializable = v8::crdtp::create_error_response(123, response);

  let bytes = serializable.to_bytes();
  assert!(!bytes.is_empty());

  let json = v8::crdtp::cbor_to_json(&bytes);
  assert!(json.is_some());
  let json_bytes = json.unwrap();
  let json_str = String::from_utf8_lossy(&json_bytes);
  assert!(json_str.contains("123"));
  assert!(json_str.contains("error"));
}

struct HybridInspectorChannel {
  responses: Vec<String>,
  notifications: Vec<String>,
  network_enabled: bool,
}

impl HybridInspectorChannel {
  fn new() -> Self {
    Self {
      responses: Vec::new(),
      notifications: Vec::new(),
      network_enabled: false,
    }
  }

  fn handle_custom_domain(
    &mut self,
    method: &str,
    call_id: i32,
    _params: &[u8],
  ) -> Option<String> {
    match method {
      "Network.enable" => {
        self.network_enabled = true;
        Some(format!(r#"{{"id":{},"result":{{}}}}"#, call_id))
      }
      "Network.disable" => {
        self.network_enabled = false;
        Some(format!(r#"{{"id":{},"result":{{}}}}"#, call_id))
      }
      "Network.getResponseBody" => Some(format!(
        r#"{{"id":{},"result":{{"body":"hello world","base64Encoded":false}}}}"#,
        call_id
      )),
      _ if method.starts_with("Network.") => Some(format!(
        r#"{{"id":{},"error":{{"code":-32601,"message":"'{}' not implemented"}}}}"#,
        call_id, method
      )),
      _ => None,
    }
  }
}

impl v8::crdtp::FrontendChannelImpl for HybridInspectorChannel {
  fn send_protocol_response(
    &mut self,
    call_id: i32,
    message: v8::crdtp::Serializable,
  ) {
    let cbor = message.to_bytes();
    if let Some(json) = v8::crdtp::cbor_to_json(&cbor) {
      let json_str = String::from_utf8_lossy(&json).to_string();
      println!("[CRDTP] Response id={}: {}", call_id, json_str);
      self.responses.push(json_str);
    }
  }

  fn send_protocol_notification(&mut self, message: v8::crdtp::Serializable) {
    let cbor = message.to_bytes();
    if let Some(json) = v8::crdtp::cbor_to_json(&cbor) {
      let json_str = String::from_utf8_lossy(&json).to_string();
      println!("[CRDTP] Notification: {}", json_str);
      self.notifications.push(json_str);
    }
  }

  fn flush_protocol_notifications(&mut self) {}
}

#[test]
fn crdtp_e2e_custom_domain_handling() {
  let mut channel_impl = HybridInspectorChannel::new();

  let json = r#"{"id":1,"method":"Network.enable","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let dispatchable = v8::crdtp::Dispatchable::new(&cbor);

  assert!(dispatchable.ok());
  assert_eq!(dispatchable.method_str(), "Network.enable");
  assert_eq!(dispatchable.call_id(), 1);

  let method = dispatchable.method_str();
  let response =
    channel_impl.handle_custom_domain(&method, dispatchable.call_id(), &[]);
  assert!(response.is_some());
  let response = response.unwrap();
  assert!(response.contains(r#""id":1"#));
  assert!(response.contains(r#""result":{}"#));
  assert!(channel_impl.network_enabled);

  let json = r#"{"id":2,"method":"Network.getResponseBody","params":{"requestId":"123"}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let dispatchable = v8::crdtp::Dispatchable::new(&cbor);

  let response = channel_impl.handle_custom_domain(
    &dispatchable.method_str(),
    dispatchable.call_id(),
    &dispatchable.params(),
  );
  assert!(response.is_some());
  let response = response.unwrap();
  assert!(response.contains("hello world"));
  assert!(response.contains(r#""base64Encoded":false"#));

  let json = r#"{"id":3,"method":"Runtime.enable","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let dispatchable = v8::crdtp::Dispatchable::new(&cbor);

  let response = channel_impl.handle_custom_domain(
    &dispatchable.method_str(),
    dispatchable.call_id(),
    &[],
  );
  assert!(response.is_none());
}

#[test]
fn crdtp_e2e_with_v8_inspector() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());

  use v8::inspector::*;

  let default_client = ClientCounter::new();
  let inspector_client =
    V8InspectorClient::new(Box::new(default_client.clone()));
  let inspector = V8Inspector::create(isolate, inspector_client);

  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let _context_scope = v8::ContextScope::new(scope, context);

  let name = b"test";
  let name_view = StringView::from(&name[..]);
  inspector.context_created(context, 1, name_view, name_view);

  let channel = ChannelCounter::new();
  let state_view = StringView::from(&b"{}"[..]);
  let session = inspector.connect(
    1,
    Channel::new(Box::new(channel.clone())),
    state_view,
    V8InspectorClientTrustLevel::FullyTrusted,
  );

  let message = r#"{"id":1,"method":"Runtime.enable"}"#;
  session.dispatch_protocol_message(StringView::from(message.as_bytes()));

  {
    let state = channel.state.borrow();
    assert_eq!(state.count_send_response, 1);
    assert!(state.count_send_notification >= 1);
  }

  assert!(V8InspectorSession::can_dispatch_method(StringView::from(
    &b"Runtime.enable"[..]
  )));

  assert!(!V8InspectorSession::can_dispatch_method(StringView::from(
    &b"Network.enable"[..]
  )));
  assert!(!V8InspectorSession::can_dispatch_method(StringView::from(
    &b"NodeRuntime.enable"[..]
  )));
  assert!(!V8InspectorSession::can_dispatch_method(StringView::from(
    &b"NodeWorker.enable"[..]
  )));

  let json =
    r#"{"id":42,"method":"Network.enable","params":{"maxPostDataSize":65536}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let dispatchable = v8::crdtp::Dispatchable::new(&cbor);

  assert!(dispatchable.ok());
  assert_eq!(dispatchable.method_str(), "Network.enable");
  assert_eq!(dispatchable.call_id(), 42);

  inspector.context_destroyed(context);
}

#[test]
fn crdtp_create_response() {
  let serializable = v8::crdtp::create_response(42, None);
  let bytes = serializable.to_bytes();
  assert!(!bytes.is_empty());

  let json = v8::crdtp::cbor_to_json(&bytes);
  assert!(json.is_some());
  let json_bytes = json.unwrap();
  let json_str = String::from_utf8_lossy(&json_bytes);
  assert!(json_str.contains("42"));
  assert!(json_str.contains("result"));
}

#[test]
fn crdtp_create_notification() {
  let serializable = v8::crdtp::create_notification("Test.event", None);
  let bytes = serializable.to_bytes();
  assert!(!bytes.is_empty());

  let json = v8::crdtp::cbor_to_json(&bytes);
  assert!(json.is_some());
  let json_bytes = json.unwrap();
  let json_str = String::from_utf8_lossy(&json_bytes);
  assert!(json_str.contains("Test.event"));
}

struct TestDomainHandler {
  enabled: bool,
}

impl TestDomainHandler {
  fn new() -> Self {
    Self { enabled: false }
  }
}

impl v8::crdtp::DomainDispatcherImpl for TestDomainHandler {
  fn dispatch(
    &mut self,
    command: &[u8],
    dispatchable: &v8::crdtp::Dispatchable,
    handle: &v8::crdtp::DomainDispatcherHandle,
  ) -> bool {
    let cmd = String::from_utf8_lossy(command);
    match cmd.as_ref() {
      "enable" => {
        self.enabled = true;
        handle.send_response(
          dispatchable.call_id(),
          v8::crdtp::DispatchResponse::success(),
          None,
        );
        true
      }
      "disable" => {
        self.enabled = false;
        handle.send_response(
          dispatchable.call_id(),
          v8::crdtp::DispatchResponse::success(),
          None,
        );
        true
      }
      _ => false,
    }
  }
}

struct SharedFrontendChannel {
  state: Rc<RefCell<TestFrontendChannelState>>,
}

struct TestFrontendChannelState {
  responses: Vec<Vec<u8>>,
  notifications: Vec<Vec<u8>>,
}

impl SharedFrontendChannel {
  fn new() -> (Self, Rc<RefCell<TestFrontendChannelState>>) {
    let state = Rc::new(RefCell::new(TestFrontendChannelState {
      responses: Vec::new(),
      notifications: Vec::new(),
    }));
    (
      Self {
        state: state.clone(),
      },
      state,
    )
  }
}

impl v8::crdtp::FrontendChannelImpl for SharedFrontendChannel {
  fn send_protocol_response(
    &mut self,
    _call_id: i32,
    message: v8::crdtp::Serializable,
  ) {
    self.state.borrow_mut().responses.push(message.to_bytes());
  }

  fn send_protocol_notification(&mut self, message: v8::crdtp::Serializable) {
    self
      .state
      .borrow_mut()
      .notifications
      .push(message.to_bytes());
  }

  fn flush_protocol_notifications(&mut self) {}
}

#[test]
fn crdtp_domain_dispatcher_wire() {
  let (channel_impl, state) = SharedFrontendChannel::new();
  let channel = v8::crdtp::FrontendChannel::new(Box::new(channel_impl));
  let mut dispatcher = v8::crdtp::UberDispatcher::new(&channel);

  let handler = Box::new(TestDomainHandler::new());
  v8::crdtp::DomainDispatcher::wire(&mut dispatcher, "Custom", handler);

  // A known method is handled before dispatch returns.
  let json = r#"{"id":1,"method":"Custom.enable","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let mut dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  assert!(dispatchable.ok());

  dispatcher.dispatch(&mut dispatchable);

  // Verify the response was actually delivered to the FrontendChannel
  {
    let s = state.borrow();
    assert_eq!(s.responses.len(), 1);
    let json_bytes = v8::crdtp::cbor_to_json(&s.responses[0]).unwrap();
    let json_str = String::from_utf8_lossy(&json_bytes);
    assert!(json_str.contains("\"id\":1"));
    assert!(json_str.contains("\"result\""));
  }

  // An unknown method in the same domain gets an immediate error response.
  let json = r#"{"id":2,"method":"Custom.unknownMethod","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let mut dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  dispatcher.dispatch(&mut dispatchable);

  // A method in a different domain also gets an immediate error response.
  let json = r#"{"id":3,"method":"Other.enable","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let mut dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  dispatcher.dispatch(&mut dispatchable);

  assert_eq!(state.borrow().responses.len(), 3);
}

#[test]
fn crdtp_dispatchable_malformed_cbor() {
  // Completely invalid bytes
  let garbage = &[0xFF, 0xFE, 0x00, 0x01];
  let dispatchable = v8::crdtp::Dispatchable::new(garbage);
  assert!(!dispatchable.ok());

  // Empty input
  let dispatchable = v8::crdtp::Dispatchable::new(&[]);
  assert!(!dispatchable.ok());

  // Truncated CBOR (valid JSON converted then chopped)
  let json = r#"{"id":1,"method":"Test.foo","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let truncated = &cbor[..cbor.len() / 2];
  let dispatchable = v8::crdtp::Dispatchable::new(truncated);
  assert!(!dispatchable.ok());
}

#[test]
fn crdtp_dispatchable_missing_fields() {
  // Missing "method" field — should parse but method is empty
  let json = r#"{"id":1,"params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  // crdtp considers missing method as ok=false
  assert!(!dispatchable.ok());

  // Missing "id" field — crdtp requires an integer id for all dispatchables
  let json = r#"{"method":"Test.event","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  assert!(!dispatchable.ok());
}

#[test]
fn crdtp_json_cbor_invalid_input() {
  // Invalid JSON
  let bad_json = b"this is not json{{{";
  let result = v8::crdtp::json_to_cbor(bad_json);
  assert!(result.is_none() || result.unwrap().is_empty());

  // Invalid CBOR for cbor_to_json
  let bad_cbor = &[0xFF, 0xFE, 0x00];
  let result = v8::crdtp::cbor_to_json(bad_cbor);
  assert!(result.is_none());

  // Empty input
  let result = v8::crdtp::cbor_to_json(&[]);
  assert!(result.is_none());
}

#[test]
fn crdtp_dispatch_unregistered_domain() {
  // Dispatch to an UberDispatcher with no domains wired at all
  let (channel_impl, state) = SharedFrontendChannel::new();
  let channel = v8::crdtp::FrontendChannel::new(Box::new(channel_impl));
  let mut dispatcher = v8::crdtp::UberDispatcher::new(&channel);

  let json = r#"{"id":1,"method":"Nonexistent.enable","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let mut dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  assert!(dispatchable.ok());

  dispatcher.dispatch(&mut dispatchable);

  let state = state.borrow();
  assert_eq!(state.responses.len(), 1);
  assert_method_not_found_response(&state.responses[0], 1);
}

#[test]
fn crdtp_domain_dispatcher_error_response() {
  // DomainDispatcher that returns an error response for a command
  struct ErrorHandler;

  impl v8::crdtp::DomainDispatcherImpl for ErrorHandler {
    fn dispatch(
      &mut self,
      command: &[u8],
      dispatchable: &v8::crdtp::Dispatchable,
      handle: &v8::crdtp::DomainDispatcherHandle,
    ) -> bool {
      let cmd = String::from_utf8_lossy(command);
      if cmd == "badCommand" {
        handle.send_response(
          dispatchable.call_id(),
          v8::crdtp::DispatchResponse::invalid_params("missing required field"),
          None,
        );
        return true;
      }
      false
    }
  }

  let (channel_impl, state) = SharedFrontendChannel::new();
  let channel = v8::crdtp::FrontendChannel::new(Box::new(channel_impl));
  let mut dispatcher = v8::crdtp::UberDispatcher::new(&channel);

  v8::crdtp::DomainDispatcher::wire(
    &mut dispatcher,
    "Test",
    Box::new(ErrorHandler),
  );

  let json = r#"{"id":5,"method":"Test.badCommand","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let mut dispatchable = v8::crdtp::Dispatchable::new(&cbor);

  dispatcher.dispatch(&mut dispatchable);

  // Verify error response was sent
  let s = state.borrow();
  assert_eq!(s.responses.len(), 1);
  let json_bytes = v8::crdtp::cbor_to_json(&s.responses[0]).unwrap();
  let json_str = String::from_utf8_lossy(&json_bytes);
  assert!(json_str.contains("\"error\""));
  assert!(json_str.contains("missing required field"));
}

#[test]
fn crdtp_multiple_domains() {
  // Wire multiple domain dispatchers and verify correct routing
  struct CountingHandler {
    call_count: usize,
  }

  impl CountingHandler {
    fn new() -> Self {
      Self { call_count: 0 }
    }
  }

  impl v8::crdtp::DomainDispatcherImpl for CountingHandler {
    fn dispatch(
      &mut self,
      command: &[u8],
      dispatchable: &v8::crdtp::Dispatchable,
      handle: &v8::crdtp::DomainDispatcherHandle,
    ) -> bool {
      let cmd = String::from_utf8_lossy(command);
      if cmd == "ping" {
        self.call_count += 1;
        handle.send_response(
          dispatchable.call_id(),
          v8::crdtp::DispatchResponse::success(),
          None,
        );
        return true;
      }
      false
    }
  }

  let (channel_impl, state) = SharedFrontendChannel::new();
  let channel = v8::crdtp::FrontendChannel::new(Box::new(channel_impl));
  let mut dispatcher = v8::crdtp::UberDispatcher::new(&channel);

  v8::crdtp::DomainDispatcher::wire(
    &mut dispatcher,
    "Alpha",
    Box::new(CountingHandler::new()),
  );
  v8::crdtp::DomainDispatcher::wire(
    &mut dispatcher,
    "Beta",
    Box::new(CountingHandler::new()),
  );

  // Dispatch to Alpha
  let json = r#"{"id":1,"method":"Alpha.ping","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let mut dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  dispatcher.dispatch(&mut dispatchable);

  // Dispatch to Beta
  let json = r#"{"id":2,"method":"Beta.ping","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let mut dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  dispatcher.dispatch(&mut dispatchable);

  // Dispatch to unknown domain
  let json = r#"{"id":3,"method":"Gamma.ping","params":{}}"#;
  let cbor = v8::crdtp::json_to_cbor(json.as_bytes()).unwrap();
  let mut dispatchable = v8::crdtp::Dispatchable::new(&cbor);
  dispatcher.dispatch(&mut dispatchable);

  // Three responses: Alpha success, Beta success, Gamma error (method not found)
  let s = state.borrow();
  assert_eq!(s.responses.len(), 3);
}

#[test]
fn crdtp_create_error_notification() {
  let response = v8::crdtp::DispatchResponse::server_error("internal failure");
  let serializable = v8::crdtp::create_error_notification(response);

  let bytes = serializable.to_bytes();
  assert!(!bytes.is_empty());

  let json = v8::crdtp::cbor_to_json(&bytes);
  assert!(json.is_some());
  let json_bytes = json.unwrap();
  let json_str = String::from_utf8_lossy(&json_bytes);
  assert!(json_str.contains("error"));
  assert!(json_str.contains("internal failure"));
}

#[test]
fn crdtp_dispatch_response_all_error_types() {
  // Verify all error constructors produce distinct error codes
  let parse = v8::crdtp::DispatchResponse::parse_error("parse");
  let invalid_req =
    v8::crdtp::DispatchResponse::invalid_request("invalid request");
  let not_found = v8::crdtp::DispatchResponse::method_not_found("not found");
  let invalid_params =
    v8::crdtp::DispatchResponse::invalid_params("invalid params");
  let server = v8::crdtp::DispatchResponse::server_error("server");

  // All should be errors
  assert!(parse.is_error());
  assert!(invalid_req.is_error());
  assert!(not_found.is_error());
  assert!(invalid_params.is_error());
  assert!(server.is_error());

  // None should be success or fall_through
  assert!(!parse.is_success());
  assert!(!parse.is_fall_through());

  // Error codes should follow JSON-RPC conventions
  // Parse error: -32700, Invalid request: -32600, Method not found: -32601
  // Invalid params: -32602, Server error: -32000
  assert_eq!(parse.code(), -32700);
  assert_eq!(invalid_req.code(), -32600);
  assert_eq!(not_found.code(), -32601);
  assert_eq!(invalid_params.code(), -32602);
  assert_eq!(server.code(), -32000);
}

#[test]
fn crdtp_dispatcher_cleanup_on_drop() {
  // Verify that dropping UberDispatcher properly cleans up DomainDispatchers
  // via the C++ destructor -> Rust Drop callback path.
  use std::sync::atomic::{AtomicUsize, Ordering};

  static DROP_COUNT: AtomicUsize = AtomicUsize::new(0);
  DROP_COUNT.store(0, Ordering::SeqCst);

  struct DropTracker;

  impl v8::crdtp::DomainDispatcherImpl for DropTracker {
    fn dispatch(
      &mut self,
      _command: &[u8],
      _dispatchable: &v8::crdtp::Dispatchable,
      _handle: &v8::crdtp::DomainDispatcherHandle,
    ) -> bool {
      false
    }
  }

  impl Drop for DropTracker {
    fn drop(&mut self) {
      DROP_COUNT.fetch_add(1, Ordering::SeqCst);
    }
  }

  {
    let channel_impl = Box::new(TestFrontendChannel::new());
    let channel = v8::crdtp::FrontendChannel::new(channel_impl);
    let mut dispatcher = v8::crdtp::UberDispatcher::new(&channel);

    v8::crdtp::DomainDispatcher::wire(
      &mut dispatcher,
      "TrackA",
      Box::new(DropTracker),
    );
    v8::crdtp::DomainDispatcher::wire(
      &mut dispatcher,
      "TrackB",
      Box::new(DropTracker),
    );

    assert_eq!(DROP_COUNT.load(Ordering::SeqCst), 0);
    // dispatcher and channel drop here
  }

  // Both DropTrackers should have been dropped via C++ destructor callback
  assert_eq!(DROP_COUNT.load(Ordering::SeqCst), 2);
}

#[test]
fn shared_isolate_moves_between_threads() {
  let _setup_guard = setup::parallel_test();

  fn run(shared: &v8::SharedIsolate, code: &str) -> i32 {
    let mut locker = shared.lock();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let context = v8::Context::new(&scope, Default::default());
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    eval(scope, code).unwrap().int32_value(scope).unwrap()
  }

  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  assert_eq!(run(&shared, "6 * 7"), 42);
  let shared = std::thread::spawn(move || {
    assert_eq!(run(&shared, "7 * 7"), 49);
    shared
  })
  .join()
  .unwrap();
  assert_eq!(run(&shared, "8 * 8"), 64);
  // Tear down on a thread other than the creating one.
  std::thread::spawn(move || drop(shared)).join().unwrap();
}

#[test]
fn shared_isolate_concurrent_use() {
  let _setup_guard = setup::parallel_test();
  let shared = Arc::new(unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  });

  // Set up a context, stash it in an isolate slot so every thread can
  // reach it, and initialize a counter.
  {
    let mut locker = shared.lock();
    let context = {
      let scope = pin!(v8::HandleScope::new(&mut *locker));
      let mut scope = scope.init();
      let context = v8::Context::new(&scope, Default::default());
      let scope = &mut v8::ContextScope::new(&mut scope, context);
      eval(scope, "globalThis.count = 0").unwrap();
      v8::Global::new(scope, context)
    };
    locker.set_slot(context);
  }

  let threads: Vec<_> = (0..4)
    .map(|_| {
      let shared_ = shared.clone();
      std::thread::spawn(move || {
        for _ in 0..25 {
          let mut locker = shared_.lock();
          let context = locker
            .get_slot::<v8::Global<v8::Context>>()
            .unwrap()
            .clone();
          let scope = pin!(v8::HandleScope::new(&mut *locker));
          let mut scope = scope.init();
          let context = v8::Local::new(&scope, context);
          let scope = &mut v8::ContextScope::new(&mut scope, context);
          eval(scope, "globalThis.count++").unwrap();
        }
      })
    })
    .collect();
  for t in threads {
    t.join().unwrap();
  }

  {
    let mut locker = shared.lock();
    let context = locker
      .get_slot::<v8::Global<v8::Context>>()
      .unwrap()
      .clone();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let context = v8::Local::new(&scope, context);
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    assert_eq!(
      eval(scope, "globalThis.count")
        .unwrap()
        .int32_value(scope)
        .unwrap(),
      100
    );
  }
}

#[test]
fn shared_isolate_deferred_global_resets_drain_at_lock_boundaries() {
  let _setup_guard = setup::parallel_test();
  let shared = Arc::new(unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  });

  let (global_a, global_b, before, after_one, after_two) = {
    let mut locker = shared.lock();
    let before = locker.get_heap_statistics().used_global_handles_size();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let global_a =
      v8::Global::new(&scope, v8::String::new(&scope, "deferred-a").unwrap());
    let after_one = scope.get_heap_statistics().used_global_handles_size();
    let global_b =
      v8::Global::new(&scope, v8::String::new(&scope, "deferred-b").unwrap());
    let after_two = scope.get_heap_statistics().used_global_handles_size();
    (global_a, global_b, before, after_one, after_two)
  };
  assert!(after_one > before);
  assert!(after_two > after_one);

  // No thread holds the Locker, so A is queued. The other thread's lock
  // acquisition must reset it before reporting the remaining handle size.
  drop(global_a);

  let (locked_tx, locked_rx) = std::sync::mpsc::channel::<usize>();
  let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
  let shared_ = shared.clone();
  let t = std::thread::spawn(move || {
    let mut locker = shared_.lock();
    let used = locker.get_heap_statistics().used_global_handles_size();
    locked_tx.send(used).unwrap();
    release_rx.recv().unwrap();
  });
  assert_eq!(locked_rx.recv().unwrap(), after_one);

  // B is queued while the other thread owns the Locker. Its final drain must
  // reset B before releasing the V8 lock.
  drop(global_b);
  release_tx.send(()).unwrap();
  t.join().unwrap();

  let mut locker = shared.lock();
  assert_eq!(
    locker.get_heap_statistics().used_global_handles_size(),
    before
  );
}

#[test]
fn shared_isolate_deferred_global_resets_race_with_teardown() {
  let _setup_guard = setup::parallel_test();
  static DROP_COUNT: AtomicUsize = AtomicUsize::new(0);
  const GLOBAL_COUNT: usize = 64;

  unsafe extern "C" fn count_and_free(buffer: *mut c_char, len: usize) {
    let slice = std::ptr::slice_from_raw_parts_mut(buffer.cast::<u8>(), len);
    unsafe { drop(Box::from_raw(slice)) };
    DROP_COUNT.fetch_add(1, Ordering::SeqCst);
  }

  DROP_COUNT.store(0, Ordering::SeqCst);
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let mut globals = {
    let mut locker = shared.lock();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let scope = scope.init();
    (0..GLOBAL_COUNT)
      .map(|_| {
        let buffer = vec![b'x'; 1024].into_boxed_slice();
        let len = buffer.len();
        let ptr = Box::into_raw(buffer).cast::<u8>().cast::<c_char>();
        let string = unsafe {
          v8::String::new_external_onebyte_raw(&scope, ptr, len, count_and_free)
        }
        .unwrap();
        v8::Global::new(&scope, string)
      })
      .collect::<Vec<_>>()
  };

  // Guarantee that teardown has queued work to close and drain, then race the
  // remaining Global drops against that close/dispose sequence.
  let late_drops = globals.split_off(GLOBAL_COUNT / 2);
  drop(globals);
  let barrier = Arc::new(std::sync::Barrier::new(2));
  let barrier_ = barrier.clone();
  let teardown = std::thread::spawn(move || {
    barrier_.wait();
    drop(shared);
  });
  barrier.wait();
  drop(late_drops);
  teardown.join().unwrap();

  assert_eq!(DROP_COUNT.load(Ordering::SeqCst), GLOBAL_COUNT);
}

#[test]
#[should_panic(expected = "already locked")]
fn shared_isolate_recursive_lock_panics() {
  let _setup_guard = setup::parallel_test();
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let _l1 = shared.lock();
  let _l2 = shared.lock();
}

#[test]
#[should_panic(expected = "not supported on shared isolates")]
fn shared_isolate_weak_panics() {
  let _setup_guard = setup::parallel_test();
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let mut locker = shared.lock();
  let scope = pin!(v8::HandleScope::new(&mut *locker));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);
  let local = v8::String::new(scope, "w").unwrap();
  let _weak = v8::Weak::new(scope, local);
}

#[test]
fn shared_isolate_rejected_weak_finalizer_has_no_side_effect() {
  let _setup_guard = setup::parallel_test();
  let called = Arc::new(AtomicBool::new(false));
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  {
    let mut locker = shared.lock();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let context = v8::Context::new(&scope, Default::default());
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    let local = v8::String::new(scope, "w").unwrap();
    let called_ = called.clone();
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
      let _ = v8::Weak::with_guaranteed_finalizer(
        scope,
        local,
        Box::new(move || {
          called_.store(true, Ordering::SeqCst);
        }),
      );
    }))
    .unwrap_err();
    let msg = err
      .downcast_ref::<String>()
      .map(|s| s.as_str())
      .or_else(|| err.downcast_ref::<&str>().copied())
      .unwrap();
    assert!(msg.contains("not supported on shared isolates"));
  }
  drop(shared);
  assert!(!called.load(Ordering::SeqCst));
}

// Keep each rejection in a separate test function. In optimized Windows ARM64
// builds, combining all three `catch_unwind` regions in one function faults
// while unwinding the first panic; each path unwinds correctly on its own.
#[test]
fn shared_isolate_global_clone_without_locker_is_rejected() {
  let _setup_guard = setup::parallel_test();
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let global = {
    let mut locker = shared.lock();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let scope = scope.init();
    let local = v8::String::new(&scope, "locked").unwrap();
    v8::Global::new(&scope, local)
  };

  let clone_err =
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| global.clone()))
      .unwrap_err();
  let clone_msg = clone_err
    .downcast_ref::<String>()
    .map(|s| s.as_str())
    .or_else(|| clone_err.downcast_ref::<&str>().copied())
    .unwrap();
  assert!(clone_msg.contains("requires holding its Locker"));

  let _locker = shared.lock();
  drop(global.clone());
}

#[test]
fn shared_isolate_global_open_under_lock() {
  let _setup_guard = setup::parallel_test();
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let global = {
    let mut locker = shared.lock();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let scope = scope.init();
    let local = v8::String::new(&scope, "locked").unwrap();
    v8::Global::new(&scope, local)
  };

  let mut locker = shared.lock();
  let value = unsafe { global.open(&mut locker) };
  let scope = pin!(v8::HandleScope::new(&mut *locker));
  let scope = scope.init();
  assert_eq!(value.to_rust_string_lossy(&scope), "locked");
}

#[test]
fn shared_isolate_js_state_across_threads() {
  let _setup_guard = setup::parallel_test();

  // Each isolate gets: a suspended generator frame (locals `a`, `b`), a
  // closure over a captured local `n`, and a suspended async-function
  // frame (local `local`) parked on an unresolved promise.
  fn init(shared: &v8::SharedIsolate, seed: i32) {
    let mut locker = shared.lock();
    let context = {
      let scope = pin!(v8::HandleScope::new(&mut *locker));
      let mut scope = scope.init();
      let context = v8::Context::new(&scope, Default::default());
      let scope = &mut v8::ContextScope::new(&mut scope, context);
      let code = format!(
        "function* fib() {{
           let a = 0, b = 1;
           for (;;) {{ yield a; [a, b] = [b, a + b]; }}
         }}
         globalThis.gen = fib();
         globalThis.counter = ((start) => {{
           let n = start;
           return () => ++n;
         }})({seed});
         globalThis.result = 0;
         (async () => {{
           let local = 7;
           const v = await new Promise((r) => {{
             globalThis.resolveIt = r;
           }});
           globalThis.result = local * v;
         }})();"
      );
      eval(scope, &code).unwrap();
      v8::Global::new(scope, context)
    };
    locker.set_slot(context);
  }

  fn run(shared: &v8::SharedIsolate, code: &str) -> i32 {
    let mut locker = shared.lock();
    let context = locker
      .get_slot::<v8::Global<v8::Context>>()
      .unwrap()
      .clone();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let context = v8::Local::new(&scope, context);
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    eval(scope, code).unwrap().int32_value(scope).unwrap()
  }

  let iso_a = Arc::new(unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  });
  let iso_b = Arc::new(unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  });

  // Init A on this thread, B on another.
  init(&iso_a, 100);
  {
    let b = iso_b.clone();
    std::thread::spawn(move || init(&b, 200)).join().unwrap();
  }

  // Resume the suspended frames from interleaved threads and isolates;
  // every value proves the frame's locals advanced exactly once per
  // resumption, wherever it ran.  fib yields: 0 1 1 2 3 5 8 ...
  assert_eq!(run(&iso_a, "gen.next().value"), 0); // A#1
  {
    let (a, b) = (iso_a.clone(), iso_b.clone());
    std::thread::spawn(move || {
      assert_eq!(run(&a, "gen.next().value"), 1); // A#2
      assert_eq!(run(&b, "gen.next().value"), 0); // B#1
      assert_eq!(run(&a, "counter()"), 101);
      assert_eq!(run(&b, "counter()"), 201);
    })
    .join()
    .unwrap();
  }
  assert_eq!(run(&iso_a, "gen.next().value"), 1); // A#3
  {
    let (a, b) = (iso_a.clone(), iso_b.clone());
    std::thread::spawn(move || {
      assert_eq!(run(&a, "gen.next().value"), 2); // A#4
      assert_eq!(run(&b, "counter()"), 202);
      assert_eq!(run(&b, "gen.next().value"), 1); // B#2
    })
    .join()
    .unwrap();
  }
  assert_eq!(run(&iso_a, "counter()"), 102);

  // Temporarily unlock A while using B on the same thread.
  {
    let mut la = iso_a.lock();
    la.unlock(|| {
      let mut lb = iso_b.lock();
      let context = lb.get_slot::<v8::Global<v8::Context>>().unwrap().clone();
      let scope = pin!(v8::HandleScope::new(&mut *lb));
      let mut scope = scope.init();
      let context = v8::Local::new(&scope, context);
      let scope = &mut v8::ContextScope::new(&mut scope, context);
      let v = eval(scope, "gen.next().value").unwrap(); // B#3
      assert_eq!(v.int32_value(scope).unwrap(), 1);
    });
    let context = la.get_slot::<v8::Global<v8::Context>>().unwrap().clone();
    let scope = pin!(v8::HandleScope::new(&mut *la));
    let mut scope = scope.init();
    let context = v8::Local::new(&scope, context);
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    let v = eval(scope, "gen.next().value").unwrap(); // A#5
    assert_eq!(v.int32_value(scope).unwrap(), 3);
  }

  // Resolve A's parked async frame from a thread it has never suspended
  // on; the auto microtask checkpoint resumes it there and the captured
  // `local` must still be 7.
  {
    let a = iso_a.clone();
    std::thread::spawn(move || {
      assert_eq!(run(&a, "globalThis.resolveIt(6); 0"), 0);
      assert_eq!(run(&a, "globalThis.result"), 42);
    })
    .join()
    .unwrap();
  }

  // Concurrent phase: both isolates stepped in parallel from separate
  // threads. Each isolate's lock serializes its own steps, so the final
  // positions are deterministic: A has had 5 + 20 = 25 next() calls,
  // B has had 3 + 20 = 23.
  let ta = {
    let a = iso_a.clone();
    std::thread::spawn(move || {
      for _ in 0..20 {
        run(&a, "gen.next().value");
      }
    })
  };
  let tb = {
    let b = iso_b.clone();
    std::thread::spawn(move || {
      for _ in 0..20 {
        run(&b, "gen.next().value");
      }
    })
  };
  ta.join().unwrap();
  tb.join().unwrap();
  assert_eq!(run(&iso_a, "gen.next().value"), 75025); // fib call #26
  assert_eq!(run(&iso_b, "gen.next().value"), 28657); // fib call #24
  assert_eq!(run(&iso_a, "counter()"), 103);
  assert_eq!(run(&iso_b, "counter()"), 203);
}

#[test]
fn shared_isolate_rust_callback_across_threads() {
  let _setup_guard = setup::parallel_test();

  static CALLBACK_THREADS: Mutex<Vec<std::thread::ThreadId>> =
    Mutex::new(Vec::new());

  // JS -> Rust reentrancy under a Locker: allocate handles, open a
  // nested scope, and call back into a JS closure (which bumps its
  // captured `n`), all from whichever thread holds the lock.
  fn rust_call_js(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
  ) {
    CALLBACK_THREADS
      .lock()
      .unwrap()
      .push(std::thread::current().id());
    let nested = pin!(v8::EscapableHandleScope::new(scope));
    let scope = &mut nested.init();
    let context = scope.get_current_context();
    let global = context.global(scope);
    let key = v8::String::new(scope, "counter").unwrap();
    let counter: v8::Local<v8::Function> =
      global.get(scope, key.into()).unwrap().try_into().unwrap();
    let recv = v8::undefined(scope).into();
    let n = counter.call(scope, recv, &[]).unwrap();
    let n = n.int32_value(scope).unwrap();
    let x = args.get(0).int32_value(scope).unwrap();
    rv.set_int32(n + x);
  }

  let shared = Arc::new(unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  });
  {
    let mut locker = shared.lock();
    let context = {
      let scope = pin!(v8::HandleScope::new(&mut *locker));
      let mut scope = scope.init();
      let context = v8::Context::new(&scope, Default::default());
      let scope = &mut v8::ContextScope::new(&mut scope, context);
      eval(
        scope,
        "globalThis.counter = ((start) => {
           let n = start;
           return () => ++n;
         })(1000);",
      )
      .unwrap();
      let func = v8::Function::new(scope, rust_call_js).unwrap();
      let key = v8::String::new(scope, "rustCallJs").unwrap();
      context
        .global(scope)
        .set(scope, key.into(), func.into())
        .unwrap();
      v8::Global::new(scope, context)
    };
    locker.set_slot(context);
  }

  fn run(shared: &v8::SharedIsolate, code: &str) -> i32 {
    let mut locker = shared.lock();
    let context = locker
      .get_slot::<v8::Global<v8::Context>>()
      .unwrap()
      .clone();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let context = v8::Local::new(&scope, context);
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    eval(scope, code).unwrap().int32_value(scope).unwrap()
  }

  // counter() yields 1001, 1002, 1003 across three threads; the Rust
  // frame in the middle must not disturb it or the scope stack.
  {
    let s = shared.clone();
    std::thread::spawn(move || {
      assert_eq!(run(&s, "rustCallJs(1)"), 1002);
    })
    .join()
    .unwrap();
  }
  assert_eq!(run(&shared, "rustCallJs(2)"), 1004);
  {
    let s = shared.clone();
    std::thread::spawn(move || {
      // Deeper reentrancy: JS -> Rust -> JS -> Rust -> JS.
      assert_eq!(run(&s, "rustCallJs(rustCallJs(3))"), 2010);
    })
    .join()
    .unwrap();
  }

  let threads = CALLBACK_THREADS.lock().unwrap();
  assert_eq!(threads.len(), 4);
  // First call, second call, and the nested pair each ran on distinct
  // threads; the nested pair shares one thread.
  assert_ne!(threads[0], threads[1]);
  assert_ne!(threads[0], threads[2]);
  assert_ne!(threads[1], threads[2]);
  assert_eq!(threads[2], threads[3]);
}

#[test]
fn shared_isolate_rejects_nested_lockers() {
  let _setup_guard = setup::parallel_test();
  let shared_a = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let shared_b = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let mut locker_a = shared_a.lock();
  // Reject nesting before constructing B's v8::Locker or entering B. If this
  // were allowed, dropping A first would leave its C++ lock permanently held.
  let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    let _locker_b = shared_b.lock();
  }))
  .unwrap_err();
  let msg = err
    .downcast_ref::<String>()
    .map(|s| s.as_str())
    .or_else(|| err.downcast_ref::<&str>().copied())
    .unwrap();
  assert!(msg.contains("another isolate is entered"));

  // The rejected acquisition has not disturbed A.
  let scope = pin!(v8::HandleScope::new(&mut *locker_a));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);
  assert_eq!(eval(scope, "6 * 7").unwrap().int32_value(scope), Some(42));
}

#[test]
fn shared_isolate_after_weak_into_raw() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let raw = {
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let mut scope = scope.init();
    let context = v8::Context::new(&scope, Default::default());
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    let obj = v8::Object::new(scope);
    v8::Weak::new(scope, obj).into_raw().unwrap()
  };

  // A raw Weak still owns callback state and must keep conversion disabled.
  let err = unsafe { isolate.try_into_shared() }.unwrap_err();
  assert_eq!(
    err.kind(),
    v8::IntoSharedErrorKind::LiveWeakHandlesOrPendingFinalizers
  );
  let mut isolate = err.into_isolate();
  drop(unsafe { v8::Weak::from_raw(&mut isolate, Some(raw)) });

  // None-path: the value is GC'd with no finalizer pending, so into_raw must
  // release the count itself.
  let weak = {
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let mut scope = scope.init();
    let context = v8::Context::new(&scope, Default::default());
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    let scope2 = pin!(v8::HandleScope::new(scope));
    let scope2 = &mut scope2.init();
    let obj2 = v8::Object::new(scope2);
    v8::Weak::new(scope2, obj2)
  };
  isolate.low_memory_notification();
  assert!(weak.into_raw().is_none());
  // Both paths now leave the count balanced for sharing to succeed.
  drop(unsafe { isolate.try_into_shared().unwrap() });
}

#[test]
fn shared_isolate_conversion_errors_return_the_isolate() {
  let _setup_guard = setup::sequential_test();

  let isolate_a = v8::Isolate::new(Default::default());
  let isolate_b = v8::Isolate::new(Default::default());
  let err = unsafe { isolate_a.try_into_shared() }.unwrap_err();
  assert_eq!(err.kind(), v8::IntoSharedErrorKind::AnotherIsolateEntered);
  drop(isolate_b);
  drop(unsafe { err.into_isolate().try_into_shared().unwrap() });

  let snapshot_creator = v8::Isolate::snapshot_creator(None, None);
  let err = unsafe { snapshot_creator.try_into_shared() }.unwrap_err();
  assert_eq!(err.kind(), v8::IntoSharedErrorKind::SnapshotCreator);
  let mut snapshot_creator = err.into_isolate();
  {
    v8::scope!(let scope, &mut snapshot_creator);
    let context = v8::Context::new(scope, Default::default());
    scope.set_default_context(context);
  }
  assert!(
    snapshot_creator
      .create_blob(v8::FunctionCodeHandling::Clear)
      .is_some()
  );
}

#[test]
fn shared_isolate_unlock_drains_globals_on_relock() {
  let _setup_guard = setup::parallel_test();
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let mut locker = shared.lock();
  let before = locker.get_heap_statistics().used_global_handles_size();
  let global = {
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let scope = scope.init();
    v8::Global::new(&scope, v8::String::new(&scope, "unlock-deferred").unwrap())
  };
  assert!(locker.get_heap_statistics().used_global_handles_size() > before);

  locker.unlock(|| drop(global));
  assert_eq!(
    locker.get_heap_statistics().used_global_handles_size(),
    before
  );
}

#[test]
fn shared_isolate_unlock_lets_another_thread_in() {
  let _setup_guard = setup::parallel_test();
  let shared = Arc::new(unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  });
  {
    let mut locker = shared.lock();
    let context = {
      let scope = pin!(v8::HandleScope::new(&mut *locker));
      let mut scope = scope.init();
      let context = v8::Context::new(&scope, Default::default());
      let scope = &mut v8::ContextScope::new(&mut scope, context);
      eval(scope, "globalThis.n = 0").unwrap();
      v8::Global::new(scope, context)
    };
    locker.set_slot(context);
  }

  fn run(shared: &v8::SharedIsolate, code: &str) -> i32 {
    let mut locker = shared.lock();
    let context = locker
      .get_slot::<v8::Global<v8::Context>>()
      .unwrap()
      .clone();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let context = v8::Local::new(&scope, context);
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    eval(scope, code).unwrap().int32_value(scope).unwrap()
  }

  let (unlocked_tx, unlocked_rx) = std::sync::mpsc::channel::<()>();
  let (done_tx, done_rx) = std::sync::mpsc::channel::<i32>();
  let shared_ = shared.clone();
  let t = std::thread::spawn(move || {
    // Only starts once the main thread is inside its unlock window; this
    // would block forever if `unlock` didn't actually release the lock.
    unlocked_rx.recv().unwrap();
    done_tx.send(run(&shared_, "++globalThis.n")).unwrap();
  });

  let mut locker = shared.lock();
  let observed = locker.unlock(|| {
    unlocked_tx.send(()).unwrap();
    done_rx.recv().unwrap()
  });
  assert_eq!(observed, 1);

  // Back under the lock: the isolate is usable again and the other
  // thread's mutation is visible.
  let context = locker
    .get_slot::<v8::Global<v8::Context>>()
    .unwrap()
    .clone();
  {
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let context = v8::Local::new(&scope, context);
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    let v = eval(scope, "globalThis.n").unwrap();
    assert_eq!(v.int32_value(scope).unwrap(), 1);
  }
  drop(locker);
  t.join().unwrap();
  assert_eq!(run(&shared, "globalThis.n"), 1);
}

#[test]
fn shared_isolate_unlock_exits_and_reenters() {
  let _setup_guard = setup::parallel_test();
  let shared_a = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let shared_b = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let mut locker_a = shared_a.lock();

  // A must no longer be the current isolate while it is unlocked, so another
  // shared isolate can be entered on this thread for the duration of `f`.
  let result = locker_a.unlock(|| {
    let mut locker_b = shared_b.lock();
    let scope = pin!(v8::HandleScope::new(&mut *locker_b));
    let mut scope = scope.init();
    let context = v8::Context::new(&scope, Default::default());
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    eval(scope, "40 + 2").unwrap().int32_value(scope).unwrap()
  });
  assert_eq!(result, 42);

  // The Unlocker destructor reacquired A's lock and the guard re-entered it.
  let scope = pin!(v8::HandleScope::new(&mut *locker_a));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);
  assert_eq!(eval(scope, "6 * 7").unwrap().int32_value(scope), Some(42));
}

#[test]
fn shared_isolate_unlock_restores_lock_on_panic() {
  let _setup_guard = setup::parallel_test();
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let mut locker = shared.lock();
  let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    locker.unlock(|| panic!("boom"));
  }))
  .unwrap_err();
  assert_eq!(err.downcast_ref::<&str>().copied(), Some("boom"));
  // The unwind must have reacquired the lock and re-entered the isolate,
  // otherwise this use — and `Locker`'s own drop — would abort.
  {
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let context = v8::Context::new(&scope, Default::default());
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    let v = eval(scope, "6 * 7").unwrap();
    assert_eq!(v.int32_value(scope).unwrap(), 42);
  }
  drop(locker);
}

#[test]
fn shared_isolate_unlock_rejects_returned_entered_isolate() {
  let _setup_guard = setup::parallel_test();
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let mut locker = shared.lock();
  let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    locker.unlock(|| v8::Isolate::new(Default::default()));
  }))
  .unwrap_err();
  let msg = err
    .downcast_ref::<String>()
    .map(|s| s.as_str())
    .or_else(|| err.downcast_ref::<&str>().copied())
    .unwrap();
  assert!(msg.contains("still entered"));

  // The returned isolate was dropped before A was relocked, so A is restored.
  let scope = pin!(v8::HandleScope::new(&mut *locker));
  let mut scope = scope.init();
  let context = v8::Context::new(&scope, Default::default());
  let scope = &mut v8::ContextScope::new(&mut scope, context);
  assert_eq!(eval(scope, "6 * 7").unwrap().int32_value(scope), Some(42));
}

#[test]
fn shared_isolate_terminate_from_thread_safe_handle() {
  let _setup_guard = setup::parallel_test();
  let shared = Arc::new(unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  });
  let (running_tx, running_rx) = std::sync::mpsc::channel::<()>();
  let shared_ = shared.clone();
  let t = std::thread::spawn(move || {
    let mut locker = shared_.lock();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let mut scope = scope.init();
    let context = v8::Context::new(&scope, Default::default());
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    let source = v8::String::new(scope, "while (true) {}").unwrap();
    let script = v8::Script::compile(scope, source, None).unwrap();
    running_tx.send(()).unwrap();
    // Terminated from the main thread; `run` returns None.
    assert!(script.run(scope).is_none());
  });

  running_rx.recv().unwrap();
  // Let the loop actually get going inside V8. `terminate_execution` is
  // sticky, so an early call would still be honoured; the sleep just makes
  // the test exercise the interesting case.
  std::thread::sleep(std::time::Duration::from_millis(200));
  // Obtain the handle while another thread holds the Locker. This must only
  // clone the handle cached by SharedIsolate, without touching V8 or its annex.
  let handle = shared.thread_safe_handle();
  assert!(handle.terminate_execution());
  t.join().unwrap();
}
#[test]
fn global_send_across_threads() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let (g1, g2) = {
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let scope = scope.init();
    let s1 = v8::String::new(&scope, "one").unwrap();
    let s2 = v8::String::new(&scope, "two").unwrap();
    (v8::Global::new(&scope, s1), v8::Global::new(&scope, s2))
  };
  // Ship both Globals to another thread; drop one there (deferred until
  // isolate teardown since that thread can't touch the isolate), and
  // send the other back.
  let g2 = std::thread::spawn(move || {
    drop(g1);
    g2
  })
  .join()
  .unwrap();
  // The returned Global is still usable on the isolate's home thread.
  {
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let scope = scope.init();
    let local = v8::Local::new(&scope, g2);
    assert_eq!(local.to_rust_string_lossy(&scope), "two");
  }
}

#[test]
fn shared_isolate_global_send() {
  let _setup_guard = setup::parallel_test();
  let shared = Arc::new(unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  });
  let global = {
    let mut locker = shared.lock();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let scope = scope.init();
    let s = v8::String::new(&scope, "hello").unwrap();
    v8::Global::new(&scope, s)
  };
  // Send the Global to another thread and use it under that thread's
  // lock: dereference, clone, and drop it there.
  let s = shared.clone();
  std::thread::spawn(move || {
    let mut locker = s.lock();
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let scope = scope.init();
    let global_ = global.clone();
    let local = v8::Local::new(&scope, global);
    assert_eq!(local.to_rust_string_lossy(&scope), "hello");
    drop(global_);
  })
  .join()
  .unwrap();
}

#[test]
fn global_clone_off_thread_panics() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let global = {
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let scope = scope.init();
    let s = v8::String::new(&scope, "nope").unwrap();
    v8::Global::new(&scope, s)
  };
  let err = std::thread::spawn(move || {
    let _ = global.clone();
  })
  .join()
  .unwrap_err();
  let msg = err
    .downcast_ref::<String>()
    .map(|s| s.as_str())
    .or_else(|| err.downcast_ref::<&str>().copied())
    .unwrap();
  assert!(msg.contains("requires being on its isolate's thread"));
}

#[test]
fn global_eq_off_thread_panics() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let (g1, g2) = {
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let scope = scope.init();
    let s = v8::String::new(&scope, "same").unwrap();
    (v8::Global::new(&scope, s), v8::Global::new(&scope, s))
  };
  let err = std::thread::spawn(move || {
    let _ = g1 == g2;
  })
  .join()
  .unwrap_err();
  let msg = err
    .downcast_ref::<String>()
    .map(|s| s.as_str())
    .or_else(|| err.downcast_ref::<&str>().copied())
    .unwrap();
  assert!(msg.contains("requires being on its isolate's thread"));
}

#[test]
fn globals_from_different_isolates_compare_false_off_thread() {
  let _setup_guard = setup::parallel_test();
  let mut isolate_a = v8::Isolate::new(Default::default());
  let global_a = {
    let scope = pin!(v8::HandleScope::new(&mut isolate_a));
    let scope = scope.init();
    let value = v8::String::new(&scope, "a").unwrap();
    v8::Global::new(&scope, value)
  };

  // Host identity can reject this comparison without touching either V8
  // object, even though A is not accessible on B's home thread.
  let equal = std::thread::spawn(move || {
    let mut isolate_b = v8::Isolate::new(Default::default());
    let global_b = {
      let scope = pin!(v8::HandleScope::new(&mut isolate_b));
      let scope = scope.init();
      let value = v8::String::new(&scope, "a").unwrap();
      v8::Global::new(&scope, value)
    };
    global_a == global_b
  })
  .join()
  .unwrap();
  assert!(!equal);
}

#[test]
fn global_hash_after_isolate_disposal_has_stable_panic() {
  let _setup_guard = setup::parallel_test();
  let global = {
    let mut isolate = v8::Isolate::new(Default::default());
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let scope = scope.init();
    let value = v8::String::new(&scope, "hash").unwrap();
    v8::Global::new(&scope, value)
  };

  let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
    let mut hasher = DefaultHasher::new();
    global.hash(&mut hasher);
  }))
  .unwrap_err();
  let msg = err
    .downcast_ref::<String>()
    .map(|s| s.as_str())
    .or_else(|| err.downcast_ref::<&str>().copied())
    .unwrap();
  assert_eq!(
    msg,
    "can't hash Global after its host Isolate has been disposed"
  );
}

#[test]
fn global_off_thread_drop_is_drained_on_home_thread() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let (global, weak) = {
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let mut scope = scope.init();
    let context = v8::Context::new(&scope, Default::default());
    let scope = &mut v8::ContextScope::new(&mut scope, context);
    let obj = v8::Object::new(scope);
    (v8::Global::new(scope, obj), v8::Weak::new(scope, obj))
  };
  // Drop the only strong handle on another thread: the cell is queued,
  // not released, so the object must survive a GC.
  std::thread::spawn(move || drop(global)).join().unwrap();
  isolate.low_memory_notification();
  assert!(!weak.is_empty());
  // Any Global created on the home thread is a drain checkpoint; after
  // it the queued cell is released and the object is collectable.
  {
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let scope = scope.init();
    let s = v8::String::new(&scope, "checkpoint").unwrap();
    let _g = v8::Global::new(&scope, s);
  }
  isolate.low_memory_notification();
  assert!(weak.is_empty());
}

#[test]
fn global_drop_from_cold_tls_destructor() {
  let _setup_guard = setup::parallel_test();
  let mut isolate = v8::Isolate::new(Default::default());
  let global = {
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let scope = scope.init();
    let value = v8::String::new(&scope, "tls").unwrap();
    v8::Global::new(&scope, value)
  };

  std::thread::spawn(move || {
    thread_local! {
      static TLS_GLOBAL: RefCell<Option<v8::Global<v8::String>>> =
        const { RefCell::new(None) };
    }
    // Do not otherwise touch rusty_v8 on this thread. The first request for
    // its thread ID therefore happens while TLS_GLOBAL is being destroyed.
    TLS_GLOBAL.with(|slot| *slot.borrow_mut() = Some(global));
  })
  .join()
  .unwrap();
}

#[test]
fn global_clone_inside_unlock_window_panics() {
  let _setup_guard = setup::parallel_test();
  let shared = unsafe {
    v8::Isolate::new(Default::default())
      .try_into_shared()
      .unwrap()
  };
  let mut locker = shared.lock();
  let global = {
    let scope = pin!(v8::HandleScope::new(&mut *locker));
    let scope = scope.init();
    let s = v8::String::new(&scope, "nope").unwrap();
    v8::Global::new(&scope, s)
  };
  // Inside the window this thread no longer holds the lock, so
  // `thread_holds_lock` must say so — a stale "yes" would let this clone
  // touch handle storage while another thread owns the isolate.
  let err = locker.unlock(|| {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
      let _ = global.clone();
    }))
    .unwrap_err()
  });
  let msg = err
    .downcast_ref::<String>()
    .map(|s| s.as_str())
    .or_else(|| err.downcast_ref::<&str>().copied())
    .unwrap();
  assert!(msg.contains("requires holding its Locker"));
  // And the shadow is restored, so cloning works again under the lock.
  let _clone = global.clone();
  drop(locker);
}

#[test]
fn local_eq_global_off_thread_panics() {
  let _setup_guard = setup::parallel_test();
  let mut isolate_a = v8::Isolate::new(Default::default());
  let global_a = {
    let scope = pin!(v8::HandleScope::new(&mut isolate_a));
    let scope = scope.init();
    let s = v8::String::new(&scope, "a").unwrap();
    v8::Global::new(&scope, s)
  };
  // Reversed operands. The `Local`-left `PartialEq` reaches the Global
  // through `Handle::assert_safe_to_access`, which has to apply the same
  // gate the `Global`-left impl does — otherwise this dereferences a
  // Global belonging to isolate A, off A's thread, from isolate B.
  let err = std::thread::spawn(move || {
    let mut isolate_b = v8::Isolate::new(Default::default());
    let scope = pin!(v8::HandleScope::new(&mut isolate_b));
    let scope = scope.init();
    let local_b = v8::String::new(&scope, "a").unwrap();
    let _ = local_b == global_a;
  })
  .join()
  .unwrap_err();
  let msg = err
    .downcast_ref::<String>()
    .map(|s| s.as_str())
    .or_else(|| err.downcast_ref::<&str>().copied())
    .unwrap();
  assert!(msg.contains("requires being on its isolate's thread"));
}
fn callable_object_callback(
  _: &mut v8::PinScope,
  args: v8::FunctionCallbackArguments,
  mut rv: v8::ReturnValue<v8::Value>,
) {
  // `data` is what was handed to `set_call_as_function_handler`.
  assert!(args.data().is_string());
  rv.set_int32(42);
}

#[test]
fn object_template_set_call_as_function_handler() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let data = v8::String::new(scope, "data").unwrap();
    let templ = v8::ObjectTemplate::new(scope);
    templ.set_call_as_function_handler(
      callable_object_callback,
      Some(data.into()),
    );

    let object = templ.new_instance(scope).unwrap();
    assert!(object.is_callable());

    let recv = v8::undefined(scope).into();
    let ret = object.call_as_function(scope, recv, &[]).unwrap();
    assert_eq!(ret.int32_value(scope).unwrap(), 42);

    // The instance is callable from JS too.
    let name = v8::String::new(scope, "callable").unwrap();
    context.global(scope).set(scope, name.into(), object.into());
    assert_eq!(
      eval(scope, "callable()")
        .unwrap()
        .int32_value(scope)
        .unwrap(),
      42
    );

    // A plain object is not callable.
    assert!(!v8::Object::new(scope).is_callable());
  }
}

#[test]
fn object_is_constructor_and_call_as_constructor() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let ctor: v8::Local<v8::Object> =
      eval(scope, "(function Foo() { this.x = 42; })")
        .unwrap()
        .try_into()
        .unwrap();
    assert!(ctor.is_constructor());
    assert!(ctor.is_callable());

    let instance: v8::Local<v8::Object> = ctor
      .call_as_constructor(scope, &[])
      .unwrap()
      .try_into()
      .unwrap();
    let key = v8::String::new(scope, "x").unwrap();
    let x = instance.get(scope, key.into()).unwrap();
    assert_eq!(x.int32_value(scope).unwrap(), 42);

    // Arrow functions are callable but not constructors.
    let arrow: v8::Local<v8::Object> =
      eval(scope, "(() => {})").unwrap().try_into().unwrap();
    assert!(arrow.is_callable());
    assert!(!arrow.is_constructor());

    // A plain object is neither.
    let plain = v8::Object::new(scope);
    assert!(!plain.is_constructor());
    assert!(plain.call_as_constructor(scope, &[]).is_none());
  }
}

#[test]
fn object_call_as_function_with_context() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    let root_scope = pin!(v8::HandleScope::new(isolate));
    let mut root_scope = root_scope.init();
    let context = v8::Context::new(&root_scope, Default::default());
    let mut scope = v8::ContextScope::new(&mut root_scope, context);

    let object: v8::Local<v8::Object> =
      eval(&mut scope, "(function () { return 1; })")
        .unwrap()
        .try_into()
        .unwrap();
    let ctor: v8::Local<v8::Object> =
      eval(&mut scope, "(function Bar() { this.y = 2; })")
        .unwrap()
        .try_into()
        .unwrap();

    let recv = v8::undefined(&scope).into();
    let ret = object
      .call_as_function_with_context(&scope, context, recv, &[])
      .unwrap();
    let instance = ctor
      .call_as_constructor_with_context(&scope, context, &[])
      .unwrap();

    let scope = &mut v8::ContextScope::new(&mut scope, context);
    assert_eq!(ret.int32_value(scope).unwrap(), 1);
    let instance: v8::Local<v8::Object> = instance.try_into().unwrap();
    let key = v8::String::new(scope, "y").unwrap();
    assert_eq!(
      instance
        .get(scope, key.into())
        .unwrap()
        .int32_value(scope)
        .unwrap(),
      2
    );
  }
}

#[test]
fn boolean_value() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  assert!(v8::Boolean::new(scope, true).value());
  assert!(!v8::Boolean::new(scope, false).value());

  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let t = eval(scope, "true").unwrap();
  let t = v8::Local::<v8::Boolean>::try_from(t).unwrap();
  assert!(t.value());

  let f = eval(scope, "1 === 2").unwrap();
  let f = v8::Local::<v8::Boolean>::try_from(f).unwrap();
  assert!(!f.value());
}

#[test]
fn is_weak_ref() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let weak_ref = eval(scope, "new WeakRef({})").unwrap();
  assert!(weak_ref.is_weak_ref());
  assert!(!weak_ref.is_wasm_null());

  let not_a_weak_ref = eval(scope, "new WeakMap()").unwrap();
  assert!(!not_a_weak_ref.is_weak_ref());

  let object = eval(scope, "({})").unwrap();
  assert!(!object.is_weak_ref());
  assert!(!object.is_wasm_null());
}

#[test]
fn string_equals() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let a = v8::String::new(scope, "hello").unwrap();
  let b = v8::String::new(scope, "hello").unwrap();
  let c = v8::String::new(scope, "world").unwrap();

  // Distinct handles with equal contents compare equal by contents.
  assert!(a.string_equals(b));
  assert!(b.string_equals(a));
  assert!(!a.string_equals(c));
  assert!(a.string_equals(a));
}

#[test]
fn internalize_string() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let a = v8::String::new(scope, "some string").unwrap();
  let b = v8::String::new(scope, "some string").unwrap();

  let a_internalized = a.internalize_string(scope);
  let b_internalized = b.internalize_string(scope);

  // Internalizing two equal strings yields the same object.
  assert_eq!(a_internalized, b_internalized);
  assert_eq!(a_internalized.to_rust_string_lossy(scope), "some string");

  let c = v8::String::new(scope, "other string").unwrap();
  assert_ne!(a_internalized, c.internalize_string(scope));
}

#[test]
fn array_iterate() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let array = eval(scope, "[10, 20, 30, 40]").unwrap();
  let array = v8::Local::<v8::Array>::try_from(array).unwrap();

  // Visit every element. Every callback below observes only the element's type
  // tag and local state: no V8 allocation, no reentry into V8, no mutation of
  // the array, no panic, and the element handle never escapes.
  let mut seen = Vec::new();
  // SAFETY: the callback does not allocate, reenter V8, mutate the array, or
  // let the element handle escape.
  let result = unsafe {
    array.iterate(scope, |index, element| {
      seen.push((index, element.is_number()));
      v8::ArrayIterationResult::Continue
    })
  };
  assert_eq!(result, Some(()));
  assert_eq!(seen, vec![(0, true), (1, true), (2, true), (3, true)]);

  // The elements are the ones we expect, read back outside of iterate().
  assert_eq!(array.length(), 4);
  for (index, expected) in [10u32, 20, 30, 40].into_iter().enumerate() {
    let value = array.get_index(scope, index as u32).unwrap();
    assert_eq!(value.uint32_value(scope).unwrap(), expected);
  }

  // Break out early.
  let mut count = 0;
  // SAFETY: as above.
  let result = unsafe {
    array.iterate(scope, |_index, _element| {
      count += 1;
      if count == 2 {
        v8::ArrayIterationResult::Break
      } else {
        v8::ArrayIterationResult::Continue
      }
    })
  };
  assert_eq!(result, Some(()));
  assert_eq!(count, 2);

  // Terminating with Exception reports failure to the caller.
  let mut count = 0;
  // SAFETY: as above.
  let result = unsafe {
    array.iterate(scope, |_index, _element| {
      count += 1;
      v8::ArrayIterationResult::Exception
    })
  };
  assert_eq!(result, None);
  assert_eq!(count, 1);

  // An empty array never invokes the callback.
  let empty = v8::Array::new(scope, 0);
  let mut called = false;
  // SAFETY: as above.
  let result = unsafe {
    empty.iterate(scope, |_index, _element| {
      called = true;
      v8::ArrayIterationResult::Continue
    })
  };
  assert_eq!(result, Some(()));
  assert!(!called);
}

#[test]
fn array_iterate_holey() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  // A holey array takes a different branch in V8's fast iteration path, which
  // substitutes `undefined` for each hole rather than passing an empty handle.
  let array = eval(scope, "[1, , 3, , ]").unwrap();
  let array = v8::Local::<v8::Array>::try_from(array).unwrap();
  assert_eq!(array.length(), 4);

  let mut seen = Vec::new();
  // SAFETY: the callback does not allocate, reenter V8, mutate the array, or
  // let the element handle escape.
  let result = unsafe {
    array.iterate(scope, |index, element| {
      seen.push((index, element.is_undefined(), element.is_number()));
      v8::ArrayIterationResult::Continue
    })
  };

  assert_eq!(result, Some(()));
  assert_eq!(
    seen,
    vec![
      (0, false, true),
      (1, true, false),
      (2, false, true),
      (3, true, false),
    ]
  );
}

#[test]
fn array_iterate_throws() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let array = eval(scope, "[10, 20, 30]").unwrap();
  let array = v8::Local::<v8::Array>::try_from(array).unwrap();

  v8::tc_scope!(let tc, scope);

  // Allocate the exception up front: V8 permits the callback to allocate only
  // if the iteration then terminates immediately, which returning `Exception`
  // does, but keeping the allocation outside the callback avoids the question
  // entirely.
  let exception: v8::Local<v8::Value> =
    v8::String::new(tc, "boom").unwrap().into();

  // Reborrow as a shared reference so the scope can be both passed to
  // iterate() and used from inside the callback.
  let tc = &*tc;

  let mut count = 0;
  // SAFETY: throwing and then immediately terminating the iteration is the
  // one reentry V8 explicitly permits (see the comment in FastIterateArray);
  // the allocation was hoisted out above, and the handle does not escape.
  let result = unsafe {
    array.iterate(tc, |_index, _element| {
      count += 1;
      tc.throw_exception(exception);
      v8::ArrayIterationResult::Exception
    })
  };

  // Terminating with `Exception` reports `None`, and the exception thrown by
  // the callback is observable through the TryCatch, as the docs describe.
  assert_eq!(result, None);
  assert_eq!(count, 1);
  assert!(tc.has_caught());
  assert!(tc.exception().unwrap().strict_equals(exception));
}

#[test]
fn find_instance_in_prototype_chain() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let base = v8::FunctionTemplate::new(scope, fortytwo_callback);
  let derived = v8::FunctionTemplate::new(scope, fortytwo_callback);
  derived.inherit(base);

  let derived_instance = derived
    .get_function(scope)
    .unwrap()
    .new_instance(scope, &[])
    .unwrap();

  // The instance itself is found for its own template...
  let found = derived_instance
    .find_instance_in_prototype_chain(scope, derived)
    .unwrap();
  assert_eq!(found, derived_instance);

  // ...and also for the template it inherits from.
  let found = derived_instance
    .find_instance_in_prototype_chain(scope, base)
    .unwrap();
  assert_eq!(found, derived_instance);

  // An unrelated template is not found anywhere in the chain.
  let unrelated = v8::FunctionTemplate::new(scope, fortytwo_callback);
  assert!(
    derived_instance
      .find_instance_in_prototype_chain(scope, unrelated)
      .is_none()
  );
}

#[test]
fn context_tagged_embedder_data() {
  use std::ffi::c_void;

  const TAG_A: u16 = 1;
  const TAG_B: u16 = 2;

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());

  let value_a: u64 = 0xabcd;
  let value_b: u64 = 0x1234;

  unsafe {
    context.set_aligned_pointer_in_embedder_data_with_tag(
      0,
      std::ptr::from_ref(&value_a) as *mut c_void,
      TAG_A,
    );
    context.set_aligned_pointer_in_embedder_data_with_tag(
      1,
      std::ptr::from_ref(&value_b) as *mut c_void,
      TAG_B,
    );
  }

  let actual_a =
    context.get_aligned_pointer_from_embedder_data_with_tag(0, TAG_A);
  assert_eq!(unsafe { *actual_a.cast::<u64>() }, value_a);

  let actual_b =
    context.get_aligned_pointer_from_embedder_data_with_tag(1, TAG_B);
  assert_eq!(unsafe { *actual_b.cast::<u64>() }, value_b);

  // The untagged accessors round-trip through the default tag.
  let value_c: u64 = 0x5678;
  unsafe {
    context.set_aligned_pointer_in_embedder_data(
      2,
      std::ptr::from_ref(&value_c) as *mut c_void,
    );
  }
  let actual_c = context.get_aligned_pointer_from_embedder_data_with_tag(
    2,
    v8::Context::EMBEDDER_DATA_TAG_DEFAULT,
  );
  assert_eq!(unsafe { *actual_c.cast::<u64>() }, value_c);

  // The largest valid tag is accepted, i.e. the range check is not off by one.
  let value_d: u64 = 0x9abc;
  let max_tag = v8::Context::EMBEDDER_DATA_TAG_COUNT - 1;
  unsafe {
    context.set_aligned_pointer_in_embedder_data_with_tag(
      3,
      std::ptr::from_ref(&value_d) as *mut c_void,
      max_tag,
    );
  }
  let actual_d =
    context.get_aligned_pointer_from_embedder_data_with_tag(3, max_tag);
  assert_eq!(unsafe { *actual_d.cast::<u64>() }, value_d);

  context.clear_all_slots();
}

// V8 only detects a tag mismatch when the sandbox is enabled; without it the
// tag is ignored and the stored pointer is returned regardless.
#[test]
#[cfg(feature = "v8_enable_sandbox")]
fn context_embedder_data_tag_mismatch_reads_null() {
  use std::ffi::c_void;

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);

  let context = v8::Context::new(scope, Default::default());

  let value: u64 = 0xabcd;
  unsafe {
    context.set_aligned_pointer_in_embedder_data_with_tag(
      0,
      std::ptr::from_ref(&value) as *mut c_void,
      1,
    );
  }

  // Reading with the tag it was written with returns the pointer...
  let matching = context.get_aligned_pointer_from_embedder_data_with_tag(0, 1);
  assert_eq!(unsafe { *matching.cast::<u64>() }, value);

  // ...and reading with any other tag returns null rather than the pointer or
  // some arbitrary value.
  let mismatched =
    context.get_aligned_pointer_from_embedder_data_with_tag(0, 2);
  assert!(mismatched.is_null());

  context.clear_all_slots();
}

#[test]
#[should_panic(expected = "embedder data tag 15 is out of range")]
fn context_embedder_data_tag_out_of_range_panics_on_set() {
  use std::ffi::c_void;

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());

  let value: u64 = 0xabcd;
  // V8 would abort the process here; the range check turns it into a panic.
  unsafe {
    context.set_aligned_pointer_in_embedder_data_with_tag(
      0,
      std::ptr::from_ref(&value) as *mut c_void,
      v8::Context::EMBEDDER_DATA_TAG_COUNT,
    );
  }
}

#[test]
#[should_panic(expected = "embedder data tag 99 is out of range")]
fn context_embedder_data_tag_out_of_range_panics_on_get() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());

  context.get_aligned_pointer_from_embedder_data_with_tag(0, 99);
}

#[test]
fn function_template_has_instance() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let templ = v8::FunctionTemplate::new(scope, fortytwo_callback);
    let func = templ.get_function(scope).unwrap();
    let instance = func.new_instance(scope, &[]).unwrap();
    assert!(templ.has_instance(instance.into()));

    let other = v8::Object::new(scope);
    assert!(!templ.has_instance(other.into()));

    let unrelated = v8::FunctionTemplate::new(scope, fortytwo_callback);
    assert!(!unrelated.has_instance(instance.into()));
  }
}

#[test]
fn function_template_without_callback() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let templ = v8::FunctionTemplate::new_without_callback(scope);
    let name = v8::String::new(scope, "Klass").unwrap();
    templ.set_class_name(name);

    // The instance template is still usable even though there is no call
    // handler, which is the main reason to build a callback-less template.
    let key = v8::String::new(scope, "answer").unwrap();
    let value = v8::Integer::new(scope, 42);
    templ.instance_template(scope).set(key.into(), value.into());

    let func = templ.get_function(scope).unwrap();
    let instance = func.new_instance(scope, &[]).unwrap();
    assert!(templ.has_instance(instance.into()));
    assert_eq!(
      instance
        .get(scope, key.into())
        .unwrap()
        .int32_value(scope)
        .unwrap(),
      42
    );

    // The template is usable as a constructor from JavaScript.
    let global = context.global(scope);
    let ctor_key = v8::String::new(scope, "Klass").unwrap();
    global.set(scope, ctor_key.into(), func.into()).unwrap();
    assert_eq!(
      eval(scope, "new Klass().answer")
        .unwrap()
        .int32_value(scope),
      Some(42)
    );
    assert!(
      eval(scope, "new Klass() instanceof Klass")
        .unwrap()
        .boolean_value(scope)
    );
  }
}

#[test]
fn template_set_lazy_data_property() {
  use std::sync::atomic::{AtomicUsize, Ordering};
  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let getter = |scope: &mut v8::PinScope,
                  _key: v8::Local<v8::Name>,
                  args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Value>| {
      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
      assert_eq!(args.data().to_rust_string_lossy(scope), "data");
      let value = v8::Integer::new(scope, 42);
      rv.set(value.into());
    };

    let key = v8::String::new(scope, "lazy").unwrap();
    let data = v8::String::new(scope, "data").unwrap();

    // Available on ObjectTemplate...
    let obj_templ = v8::ObjectTemplate::new(scope);
    obj_templ.set_lazy_data_property(
      key.into(),
      getter,
      Some(data.into()),
      v8::PropertyAttribute::NONE,
    );
    let obj = obj_templ.new_instance(scope).unwrap();

    let global = context.global(scope);
    let obj_key = v8::String::new(scope, "obj").unwrap();
    global.set(scope, obj_key.into(), obj.into()).unwrap();

    assert_eq!(
      eval(scope, "obj.lazy").unwrap().int32_value(scope),
      Some(42)
    );
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
    // The second read hits the materialized data property, not the getter.
    assert_eq!(
      eval(scope, "obj.lazy").unwrap().int32_value(scope),
      Some(42)
    );
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);

    // ...and on FunctionTemplate, where it installs a static property on the
    // constructor itself.
    CALL_COUNT.store(0, Ordering::SeqCst);
    let fn_templ = v8::FunctionTemplate::new(scope, fortytwo_callback);
    fn_templ.set_lazy_data_property(
      key.into(),
      getter,
      Some(data.into()),
      v8::PropertyAttribute::NONE,
    );
    let func = fn_templ.get_function(scope).unwrap();
    let fn_key = v8::String::new(scope, "Klass").unwrap();
    global.set(scope, fn_key.into(), func.into()).unwrap();
    assert_eq!(
      eval(scope, "Klass.lazy").unwrap().int32_value(scope),
      Some(42)
    );
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
  }
}

#[test]
fn template_set_native_data_property() {
  use std::sync::atomic::{AtomicUsize, Ordering};
  static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let getter = |scope: &mut v8::PinScope,
                  _key: v8::Local<v8::Name>,
                  _args: v8::PropertyCallbackArguments,
                  mut rv: v8::ReturnValue<v8::Value>| {
      CALL_COUNT.fetch_add(1, Ordering::SeqCst);
      let value = v8::Integer::new(scope, 42);
      rv.set(value.into());
    };

    // Reachable from FunctionTemplate, which previously had no binding for it.
    let fn_templ = v8::FunctionTemplate::new(scope, fortytwo_callback);
    let key = v8::String::new(scope, "native").unwrap();
    fn_templ.set_native_data_property(
      key.into(),
      v8::AccessorConfiguration::new(getter),
    );

    let func = fn_templ.get_function(scope).unwrap();
    let global = context.global(scope);
    let fn_key = v8::String::new(scope, "Klass").unwrap();
    global.set(scope, fn_key.into(), func.into()).unwrap();

    assert_eq!(
      eval(scope, "Klass.native").unwrap().int32_value(scope),
      Some(42)
    );
    // Unlike a lazy data property, the callback runs on every access.
    assert_eq!(
      eval(scope, "Klass.native").unwrap().int32_value(scope),
      Some(42)
    );
    assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 2);
  }
}

#[test]
fn dictionary_template() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let templ = v8::DictionaryTemplate::new(scope, &["a", "b", "c"]);

    let one = v8::Integer::new(scope, 1);
    let two = v8::Integer::new(scope, 2);
    let obj = templ
      .new_instance(scope, &[Some(one.into()), None, Some(two.into())])
      .unwrap();

    let global = context.global(scope);
    let key = v8::String::new(scope, "obj").unwrap();
    global.set(scope, key.into(), obj.into()).unwrap();

    assert_eq!(eval(scope, "obj.a").unwrap().int32_value(scope), Some(1));
    // A `None` value means the property is not created at all.
    assert!(eval(scope, "obj.b").unwrap().is_undefined());
    assert!(!eval(scope, r#""b" in obj"#).unwrap().boolean_value(scope));
    assert_eq!(eval(scope, "obj.c").unwrap().int32_value(scope), Some(2));
    assert_eq!(
      eval(scope, "Object.keys(obj).join(',')")
        .unwrap()
        .to_rust_string_lossy(scope),
      "a,c"
    );

    // Round-trips through `Data`.
    let data: v8::Local<v8::Data> = templ.into();
    assert!(data.is_dictionary_template());
    let back: v8::Local<v8::DictionaryTemplate> = data.try_into().unwrap();
    assert_eq!(back, templ);
  }
}

#[test]
#[should_panic(expected = "U+00E9")]
fn dictionary_template_non_ascii_name() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    // Since V8 15.8 the declared names must be ASCII.
    let _ = v8::DictionaryTemplate::new(scope, &["café"]);
  }
}

#[test]
#[should_panic(expected = "U+1F600")]
fn dictionary_template_unrepresentable_name() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    // Non-ASCII names cannot be expressed through this V8 API.
    let _ = v8::DictionaryTemplate::new(scope, &["😀"]);
  }
}

#[test]
fn array_buffer_backing_store_modes() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let zeroed = v8::ArrayBuffer::new_backing_store_with_mode(
      scope,
      16,
      v8::BackingStoreOnFailureMode::ReturnNull,
    )
    .unwrap();
    assert_eq!(zeroed.byte_length(), 16);
    assert!(zeroed.iter().all(|b| b.get() == 0));
    assert!(!zeroed.is_shared());

    // SAFETY: every byte is written before anything reads the backing store.
    let uninit = unsafe {
      v8::ArrayBuffer::new_backing_store_uninitialized(
        scope,
        16,
        v8::BackingStoreOnFailureMode::ReturnNull,
      )
    }
    .unwrap();
    assert_eq!(uninit.byte_length(), 16);
    for byte in uninit.iter() {
      byte.set(7);
    }
    assert!(uninit.iter().all(|b| b.get() == 7));

    // kReturnNull maps to a fallible Rust return rather than an OOM crash.
    // Asking for more than the maximum is rejected outright, without V8
    // attempting (and failing) a huge allocation first.
    assert!(
      v8::ArrayBuffer::new_backing_store_with_mode(
        scope,
        v8::ArrayBuffer::MAX_BYTE_LENGTH + 1,
        v8::BackingStoreOnFailureMode::ReturnNull,
      )
      .is_none()
    );
  }
}

#[test]
fn shared_array_buffer_backing_store_modes() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let bs = v8::SharedArrayBuffer::new_backing_store_with_mode(
      scope,
      8,
      v8::BackingStoreOnFailureMode::ReturnNull,
    )
    .unwrap();
    assert_eq!(bs.byte_length(), 8);
    assert!(bs.is_shared());
    assert!(bs.iter().all(|b| b.get() == 0));

    // SAFETY: every byte is written before anything reads the backing store.
    let uninit = unsafe {
      v8::SharedArrayBuffer::new_backing_store_uninitialized(
        scope,
        8,
        v8::BackingStoreOnFailureMode::ReturnNull,
      )
    }
    .unwrap();
    assert_eq!(uninit.byte_length(), 8);
    for byte in uninit.iter() {
      byte.set(3);
    }
    assert!(uninit.iter().all(|b| b.get() == 3));

    assert!(
      v8::SharedArrayBuffer::new_backing_store_with_mode(
        scope,
        v8::ArrayBuffer::MAX_BYTE_LENGTH + 1,
        v8::BackingStoreOnFailureMode::ReturnNull,
      )
      .is_none()
    );
  }
}

#[test]
fn array_buffer_maybe_new() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let ab = v8::ArrayBuffer::maybe_new(scope, 32).unwrap();
    assert_eq!(ab.byte_length(), 32);
    assert!(!ab.is_resizable_by_user_javascript());
    assert!(!ab.is_immutable());

    // SAFETY: every byte is written before the buffer is read or reaches
    // JavaScript.
    let uninit =
      unsafe { v8::ArrayBuffer::maybe_new_uninitialized(scope, 32) }.unwrap();
    assert_eq!(uninit.byte_length(), 32);
    for byte in uninit.get_backing_store().iter() {
      byte.set(0);
    }

    // `MAX_BYTE_LENGTH` is the largest length V8 accepts at all; anything
    // beyond it yields `None` instead of an out-of-memory crash.
    let max = v8::ArrayBuffer::MAX_BYTE_LENGTH;
    assert!(max > 0);
    assert_eq!(max, v8::TypedArray::MAX_BYTE_LENGTH);
    assert!(v8::ArrayBuffer::maybe_new(scope, max + 1).is_none());
  }
}

#[test]
fn array_buffer_resizable_backing_store() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let bs = v8::ArrayBuffer::new_resizable_backing_store(8, 64);
    assert_eq!(bs.byte_length(), 8);
    assert_eq!(bs.max_byte_length(), 64);
    assert!(bs.is_resizable_by_user_javascript());

    let ab = v8::ArrayBuffer::with_backing_store(scope, &bs.make_shared());
    assert!(ab.is_resizable_by_user_javascript());

    let global = context.global(scope);
    let key = v8::String::new(scope, "ab").unwrap();
    global.set(scope, key.into(), ab.into()).unwrap();
    assert_eq!(
      eval(scope, "ab.maxByteLength").unwrap().int32_value(scope),
      Some(64)
    );
    eval(scope, "ab.resize(32)").unwrap();
    assert_eq!(ab.byte_length(), 32);

    // A non-resizable backing store reports its own length as the maximum.
    let fixed = v8::ArrayBuffer::new_backing_store(scope, 16);
    assert_eq!(fixed.max_byte_length(), 16);
    assert!(!fixed.is_resizable_by_user_javascript());
  }
}

#[test]
fn shared_array_buffer_data() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let sab = v8::SharedArrayBuffer::new(scope, 16).unwrap();
    let data = sab.data().unwrap();
    let backing_store = sab.get_backing_store();
    assert_eq!(data, backing_store.data().unwrap());

    backing_store[3].set(7);
    let byte = unsafe { *data.cast::<u8>().as_ptr().add(3) };
    assert_eq!(byte, 7);
  }
}

#[test]
fn typed_arrays_over_shared_array_buffer() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let sab = v8::SharedArrayBuffer::new(scope, 64).unwrap();

    let u8a = v8::Uint8Array::new_with_shared_buffer(scope, sab, 0, 8).unwrap();
    assert_eq!(u8a.byte_length(), 8);
    assert_eq!(u8a.length(), 8);

    let f64a =
      v8::Float64Array::new_with_shared_buffer(scope, sab, 8, 4).unwrap();
    assert_eq!(f64a.byte_length(), 32);
    assert_eq!(f64a.byte_offset(), 8);
    assert_eq!(f64a.length(), 4);

    let i32a =
      v8::Int32Array::new_with_shared_buffer(scope, sab, 40, 4).unwrap();
    assert_eq!(i32a.length(), 4);

    let big =
      v8::BigInt64Array::new_with_shared_buffer(scope, sab, 56, 1).unwrap();
    assert_eq!(big.length(), 1);

    let dv = v8::DataView::new_with_shared_buffer(scope, sab, 16, 16);
    assert_eq!(dv.byte_offset(), 16);
    assert_eq!(dv.byte_length(), 16);

    // Writes through the SharedArrayBuffer are visible in the views.
    let backing_store = sab.get_backing_store();
    backing_store[0].set(123);

    let global = context.global(scope);
    let key = v8::String::new(scope, "u8").unwrap();
    global.set(scope, key.into(), u8a.into()).unwrap();
    assert_eq!(eval(scope, "u8[0]").unwrap().int32_value(scope), Some(123));
    assert!(
      eval(scope, "u8.buffer instanceof SharedArrayBuffer")
        .unwrap()
        .boolean_value(scope)
    );
  }
}

#[test]
fn default_allocator_for_isolate_group() {
  let _setup_guard = setup::parallel_test();
  let group = v8::IsolateGroup::get_default();
  let allocator = v8::new_default_allocator_for_group(&group);
  // V8 only offers the group-scoped allocator in multi-cage pointer
  // compression builds, which is exactly when new groups can be created.
  assert_eq!(
    allocator.is_some(),
    v8::IsolateGroup::can_create_new_groups()
  );
}

#[test]
fn cached_data_compatibility_check() {
  const CODE: &str = "1 + 1";
  let _setup_guard = setup::parallel_test();

  let code_cache = {
    let isolate = &mut v8::Isolate::new(Default::default());
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let code = v8::String::new(scope, CODE).unwrap();
    let mut source = v8::script_compiler::Source::new(code, None);
    let script = v8::script_compiler::compile_unbound_script(
      scope,
      &mut source,
      v8::script_compiler::CompileOptions::EagerCompile,
      v8::script_compiler::NoCacheReason::NoReason,
    )
    .unwrap();
    script.create_code_cache().unwrap().to_vec()
  };

  let isolate = &mut v8::Isolate::new(Default::default());
  v8::scope!(let scope, isolate);
  let context = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, context);

  let mut cached_data = v8::CachedData::new(&code_cache);
  assert_eq!(
    cached_data.compatibility_check(scope),
    v8::script_compiler::CompatibilityCheckResult::Success
  );

  // Garbage does not carry V8's code cache magic number.
  let mut garbage = v8::CachedData::new(&[0u8; 64]);
  assert_ne!(
    garbage.compatibility_check(scope),
    v8::script_compiler::CompatibilityCheckResult::Success
  );
}

#[test]
fn compile_options_is_valid() {
  use v8::script_compiler::CompileOptions;

  assert!(CompileOptions::NoCompileOptions.is_valid());
  assert!(CompileOptions::EagerCompile.is_valid());
  assert!(CompileOptions::ConsumeCodeCache.is_valid());
  assert!(CompileOptions::ProduceCompileHints.is_valid());
  assert!(CompileOptions::ConsumeCompileHints.is_valid());
  // Producing and consuming a code cache at the same time is not a valid
  // combination.
  assert!(
    !(CompileOptions::ConsumeCodeCache | CompileOptions::EagerCompile)
      .is_valid()
  );
  assert!(
    !(CompileOptions::ProduceCompileHints
      | CompileOptions::ConsumeCompileHints)
      .is_valid()
  );
}

#[test]
fn context_disposed_notification() {
  let _setup_guard = setup::parallel_test();
  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let _context = v8::Context::new(scope, Default::default());
  }
  isolate.context_disposed_notification(v8::ContextDependants::NoDependants);
  isolate.context_disposed_notification(v8::ContextDependants::SomeDependants);
}

#[test]
fn temporal_host_system_utc_epoch_nanoseconds_callback() {
  let _setup_guard = setup::parallel_test();

  unsafe extern "C" fn callback(_context: v8::Local<v8::Context>) -> i64 {
    1_700_000_000_000_000_000
  }

  let isolate = &mut v8::Isolate::new(Default::default());
  {
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    context.set_temporal_host_system_utc_epoch_nanoseconds_callback(callback);
    let scope = &mut v8::ContextScope::new(scope, context);

    let now = eval(scope, "Temporal.Now.instant().epochNanoseconds.toString()")
      .unwrap()
      .to_rust_string_lossy(scope);
    assert_eq!(now, "1700000000000000000");
  }
}
