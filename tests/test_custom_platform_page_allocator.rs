use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

#[derive(Default)]
struct Stats {
  // Largest single allocation V8 asked for.
  max_requested: AtomicUsize,
  // Allocations permitted by `on_allocate_pages` but not yet reported back
  // through `on_pages_allocated`.
  in_flight: AtomicUsize,
  allocated: AtomicUsize,
  rejected: AtomicUsize,
  freed: AtomicUsize,
  // Allocations at or above this size are rejected.
  limit: AtomicUsize,
}

struct PageAllocatorPlatform {
  stats: Arc<Stats>,
}

impl v8::PlatformImpl for PageAllocatorPlatform {
  fn wrap_page_allocator(&self) -> bool {
    true
  }

  fn on_allocate_pages(
    &self,
    length: usize,
    _alignment: usize,
    _permissions: v8::PagePermission,
  ) -> bool {
    self.stats.max_requested.fetch_max(length, Ordering::SeqCst);
    if length >= self.stats.limit.load(Ordering::SeqCst) {
      self.stats.rejected.fetch_add(1, Ordering::SeqCst);
      return false;
    }
    self.stats.in_flight.fetch_add(1, Ordering::SeqCst);
    true
  }

  fn on_pages_allocated(
    &self,
    address: *mut std::ffi::c_void,
    _length: usize,
    _permissions: v8::PagePermission,
  ) {
    self.stats.in_flight.fetch_sub(1, Ordering::SeqCst);
    if !address.is_null() {
      self.stats.allocated.fetch_add(1, Ordering::SeqCst);
    }
  }

  fn on_free_pages(&self, _address: *mut std::ffi::c_void, _length: usize) {
    self.stats.freed.fetch_add(1, Ordering::SeqCst);
  }
}

fn eval<'s>(
  scope: &mut v8::PinScope<'s, '_>,
  code: &str,
) -> Option<v8::Local<'s, v8::Value>> {
  let source = v8::String::new(scope, code).unwrap();
  let script = v8::Script::compile(scope, source, None).unwrap();
  script.run(scope)
}

#[test]
fn custom_platform_page_allocator_hooks() {
  let stats = Arc::new(Stats {
    limit: AtomicUsize::new(usize::MAX),
    ..Default::default()
  });

  v8::V8::initialize_platform(
    v8::new_custom_platform(
      0,
      false,
      false,
      PageAllocatorPlatform {
        stats: stats.clone(),
      },
    )
    .make_shared(),
  );
  v8::V8::initialize();

  {
    let isolate = &mut v8::Isolate::new(Default::default());
    v8::scope!(let scope, isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);

    let result = eval(scope, "1 + 2").unwrap();
    assert_eq!(result.uint32_value(scope), Some(3));

    // Outside the sandbox, resizable ArrayBuffers reserve their
    // `maxByteLength` through the platform page allocator.
    #[cfg(not(feature = "v8_enable_sandbox"))]
    {
      const MAX: usize = 64 << 20;
      // V8 reserves its (larger) code range when the isolate is created, so
      // reset the counters to observe only the ArrayBuffer reservation.
      stats.max_requested.store(0, Ordering::SeqCst);
      stats.allocated.store(0, Ordering::SeqCst);
      eval(
        scope,
        "globalThis.rab = new ArrayBuffer(16, { maxByteLength: 64 << 20 })",
      )
      .unwrap();
      assert!(stats.max_requested.load(Ordering::SeqCst) >= MAX);
      assert!(stats.max_requested.load(Ordering::SeqCst) < 2 * MAX);
      assert!(stats.allocated.load(Ordering::SeqCst) > 0);

      // Reject reservations at or above 1 GiB; the allocation surfaces in JS
      // as a RangeError instead of crashing.
      stats.limit.store(1 << 30, Ordering::SeqCst);
      let result = eval(
        scope,
        r#"
          let rejected = false;
          try { new ArrayBuffer(0, { maxByteLength: 2 ** 31 }); }
          catch (e) { rejected = e instanceof RangeError; }
          rejected
        "#,
      )
      .unwrap();
      assert!(result.is_true());
      assert!(stats.rejected.load(Ordering::SeqCst) > 0);
      stats.limit.store(usize::MAX, Ordering::SeqCst);
    }
  }

  // Every permitted allocation was reported back exactly once.
  assert_eq!(stats.in_flight.load(Ordering::SeqCst), 0);
}
