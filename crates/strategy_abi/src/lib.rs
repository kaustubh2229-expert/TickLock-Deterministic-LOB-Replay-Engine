//! Stable external strategy ABI.  The data structures contain pointers and lengths only; no Rust
//! trait objects or allocator-owned strings cross the boundary.

#![deny(unsafe_op_in_unsafe_fn)]

use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicUsize, Ordering};
use core_types::{Price, Qty, Side, TimestampNs};

pub const STRATEGY_ABI_VERSION: u32 = 1;

/// One visible level in a caller-owned L2 book view. Price and quantity use `core_types` scale.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct L2Level {
    pub price: Price,
    pub qty: Qty,
    pub order_count: u32,
    pub _pad: u32,
}

/// Borrowed, read-only L2 view passed to ABI callbacks.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BookView {
    pub timestamp: TimestampNs,
    pub symbol_id: u32,
    pub bid_ptr: *const L2Level,
    pub bid_len: u32,
    pub ask_ptr: *const L2Level,
    pub ask_len: u32,
}

/// Fixed-layout order request emitted by a strategy callback.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct OrderIntent {
    pub timestamp: TimestampNs,
    pub order_id: u64,
    pub symbol_id: u32,
    pub side: Side,
    pub _pad: [u8; 3],
    pub price: Price,
    pub qty: Qty,
}

/// Bounded lock-free single-producer/single-consumer intent queue for the native/Python boundary.
/// Producers and consumers own opposite cursors; the ring never allocates after construction and
/// preserves callback order.
pub struct IntentRing<const N: usize> {
    slots: [UnsafeCell<OrderIntent>; N],
    write: AtomicUsize,
    read: AtomicUsize,
}

// SAFETY: Only the producer writes a slot before publishing `write`; only the consumer reads a
// published slot before advancing `read`. OrderIntent contains no interior references.
unsafe impl<const N: usize> Send for IntentRing<N> {}
unsafe impl<const N: usize> Sync for IntentRing<N> {}

impl<const N: usize> IntentRing<N> {
    const EMPTY: OrderIntent = OrderIntent {
        timestamp: TimestampNs::ZERO,
        order_id: 0,
        symbol_id: 0,
        side: Side::Bid,
        _pad: [0; 3],
        price: Price::ZERO,
        qty: Qty::ZERO,
    };

    pub fn new() -> Self {
        assert!(N > 0, "IntentRing capacity must be non-zero");
        Self {
            slots: [const { UnsafeCell::new(Self::EMPTY) }; N],
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub fn try_push(&self, intent: OrderIntent) -> Result<(), OrderIntent> {
        let write = self.write.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        if write.wrapping_sub(read) >= N {
            return Err(intent);
        }
        // SAFETY: This slot is not readable until the release store below and belongs solely to
        // the producer while the write cursor points at it.
        unsafe { self.slots[write % N].get().write(intent) };
        self.write.store(write.wrapping_add(1), Ordering::Release);
        Ok(())
    }

    #[inline]
    pub fn try_pop(&self) -> Option<OrderIntent> {
        let read = self.read.load(Ordering::Relaxed);
        let write = self.write.load(Ordering::Acquire);
        if read == write {
            return None;
        }
        // SAFETY: Acquire observes the producer's initialized slot and the consumer exclusively
        // owns it until the release store advances `read`.
        let intent = unsafe { self.slots[read % N].get().read() };
        self.read.store(read.wrapping_add(1), Ordering::Release);
        Some(intent)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.write
            .load(Ordering::Acquire)
            .wrapping_sub(self.read.load(Ordering::Acquire))
            .min(N)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<const N: usize> Default for IntentRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// One trade or fill notification passed to a strategy callback.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct FillEvent {
    pub timestamp: TimestampNs,
    pub order_id: u64,
    pub price: Price,
    pub qty: Qty,
    pub side: Side,
    pub _pad: [u8; 7],
}

/// Callback supplied to a plugin for emitting an intent into the caller-owned output buffer.
pub type EmitFn = unsafe extern "C" fn(ctx: *mut c_void, intent: *const OrderIntent) -> bool;

/// Versioned callback table implemented by an external strategy library.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct StrategyVTable {
    pub abi_version: u32,
    pub user_data: *mut c_void,
    pub on_book_update:
        Option<unsafe extern "C" fn(*mut c_void, *const BookView, EmitFn, *mut c_void)>,
    pub on_trade: Option<unsafe extern "C" fn(*mut c_void, *const FillEvent, EmitFn, *mut c_void)>,
    pub on_fill: Option<unsafe extern "C" fn(*mut c_void, *const FillEvent, EmitFn, *mut c_void)>,
    pub on_timer: Option<unsafe extern "C" fn(*mut c_void, TimestampNs, EmitFn, *mut c_void)>,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void)>,
}

impl StrategyVTable {
    #[must_use]
    pub const fn is_compatible(&self) -> bool {
        self.abi_version == STRATEGY_ABI_VERSION
    }
}

#[cfg(feature = "dynamic")]
pub mod dynamic {
    use super::*;
    use libloading::{Library, Symbol};

    #[repr(C)]
    struct EmitContext {
        ptr: *mut OrderIntent,
        cap: usize,
        len: usize,
    }

    unsafe extern "C" fn emit_into_slice(ctx: *mut c_void, intent: *const OrderIntent) -> bool {
        if ctx.is_null() || intent.is_null() {
            return false;
        }
        // SAFETY: `ctx` is created by an invocation method below and remains valid for the
        // synchronous plugin callback. The output pointer references the caller's slice.
        let context = unsafe { &mut *ctx.cast::<EmitContext>() };
        if context.len == context.cap {
            return false;
        }
        // SAFETY: The plugin supplies a valid OrderIntent pointer for the callback duration.
        let value = unsafe { *intent };
        // SAFETY: `len < cap` guarantees the destination is within the caller-owned slice.
        unsafe { context.ptr.add(context.len).write(value) };
        context.len += 1;
        true
    }

    #[derive(Debug)]
    pub enum LoadError {
        Library(libloading::Error),
        AbiVersionMismatch(u32),
    }
    impl From<libloading::Error> for LoadError {
        fn from(error: libloading::Error) -> Self {
            Self::Library(error)
        }
    }

    pub type CreateStrategyFn = unsafe extern "C" fn() -> StrategyVTable;
    pub struct DynamicStrategy {
        _library: Library,
        pub vtable: StrategyVTable,
    }
    impl DynamicStrategy {
        /// Loads `strategy_create_v1` and keeps the library alive for the vtable lifetime.
        pub unsafe fn load(path: &std::path::Path) -> Result<Self, LoadError> {
            // SAFETY: The caller owns the policy decision to load the named dynamic library;
            // the handle remains alive in `DynamicStrategy` for every symbol use.
            let library = unsafe { Library::new(path)? };
            // SAFETY: The plugin contract requires an exported `strategy_create_v1` symbol with
            // the exact `CreateStrategyFn` signature.
            let create: Symbol<CreateStrategyFn> = unsafe { library.get(b"strategy_create_v1\0")? };
            // SAFETY: The loaded symbol has the ABI-checked function signature above.
            let vtable = unsafe { create() };
            if !vtable.is_compatible() {
                return Err(LoadError::AbiVersionMismatch(vtable.abi_version));
            }
            Ok(Self {
                _library: library,
                vtable,
            })
        }

        #[inline]
        fn emit_context(out: &mut [OrderIntent]) -> EmitContext {
            EmitContext {
                ptr: out.as_mut_ptr(),
                cap: out.len(),
                len: 0,
            }
        }

        /// Invokes the plugin synchronously without allocating; returned intents are written to
        /// the caller-owned output slice in callback order.
        pub fn on_book_update(&mut self, view: &BookView, out: &mut [OrderIntent]) -> usize {
            let mut context = Self::emit_context(out);
            if let Some(callback) = self.vtable.on_book_update {
                // SAFETY: ABI-compatible plugin callback and synchronous borrowed arguments.
                unsafe {
                    callback(
                        self.vtable.user_data,
                        view as *const BookView,
                        emit_into_slice,
                        (&mut context as *mut EmitContext).cast(),
                    )
                };
            }
            context.len
        }

        pub fn on_trade(&mut self, trade: &FillEvent, out: &mut [OrderIntent]) -> usize {
            self.invoke_fill(self.vtable.on_trade, trade, out)
        }

        pub fn on_fill(&mut self, fill: &FillEvent, out: &mut [OrderIntent]) -> usize {
            self.invoke_fill(self.vtable.on_fill, fill, out)
        }

        fn invoke_fill(
            &mut self,
            callback: Option<
                unsafe extern "C" fn(*mut c_void, *const FillEvent, EmitFn, *mut c_void),
            >,
            event: &FillEvent,
            out: &mut [OrderIntent],
        ) -> usize {
            let mut context = Self::emit_context(out);
            if let Some(callback) = callback {
                // SAFETY: ABI-compatible plugin callback and synchronous borrowed arguments.
                unsafe {
                    callback(
                        self.vtable.user_data,
                        event as *const FillEvent,
                        emit_into_slice,
                        (&mut context as *mut EmitContext).cast(),
                    )
                };
            }
            context.len
        }

        pub fn on_timer(&mut self, timestamp: TimestampNs, out: &mut [OrderIntent]) -> usize {
            let mut context = Self::emit_context(out);
            if let Some(callback) = self.vtable.on_timer {
                // SAFETY: ABI-compatible plugin callback and synchronous borrowed arguments.
                unsafe {
                    callback(
                        self.vtable.user_data,
                        timestamp,
                        emit_into_slice,
                        (&mut context as *mut EmitContext).cast(),
                    )
                };
            }
            context.len
        }
    }

    impl Drop for DynamicStrategy {
        fn drop(&mut self) {
            if let Some(destroy) = self.vtable.destroy {
                // SAFETY: The vtable owns the user data and its library remains loaded until
                // after this destructor returns.
                unsafe { destroy(self.vtable.user_data) };
            }
        }
    }
}

#[cfg(feature = "python")]
pub mod python {
    use crate::L2Level;
    use pyo3::prelude::*;
    use pyo3::types::PyMemoryView;

    #[pyclass]
    pub struct PythonL2View {
        #[pyo3(get)]
        pub timestamp_ns: u64,
        #[pyo3(get)]
        pub symbol_id: u32,
        bid_memory: Py<PyAny>,
        ask_memory: Py<PyAny>,
    }
    #[pymethods]
    impl PythonL2View {
        #[getter]
        pub fn bids<'py>(&self, py: Python<'py>) -> Bound<'py, PyAny> {
            self.bid_memory.bind(py).clone()
        }
        #[getter]
        pub fn asks<'py>(&self, py: Python<'py>) -> Bound<'py, PyAny> {
            self.ask_memory.bind(py).clone()
        }
    }

    impl PythonL2View {
        /// Builds a Python view whose bid/ask properties are read-only memoryviews over the
        /// caller-owned `L2Level` arrays. The caller must keep those arrays alive while Python
        /// retains the returned object.
        pub fn from_raw<'py>(
            py: Python<'py>,
            timestamp_ns: u64,
            symbol_id: u32,
            bid_ptr: *const L2Level,
            bid_len: usize,
            ask_ptr: *const L2Level,
            ask_len: usize,
        ) -> PyResult<Py<PythonL2View>> {
            let bids = l2_memoryview(py, bid_ptr, bid_len)?.unbind().into_any();
            let asks = l2_memoryview(py, ask_ptr, ask_len)?.unbind().into_any();
            Py::new(
                py,
                Self {
                    timestamp_ns,
                    symbol_id,
                    bid_memory: bids,
                    ask_memory: asks,
                },
            )
        }
    }

    /// Creates a read-only Python memoryview over the caller-owned contiguous L2 array. The
    /// caller must keep the backing book alive until Python releases the view; this function does
    /// not copy level data and is intended for the synchronous research callback boundary.
    pub fn l2_memoryview<'py>(
        py: Python<'py>,
        levels: *const L2Level,
        count: usize,
    ) -> PyResult<Bound<'py, PyMemoryView>> {
        if count == 0 {
            return PyMemoryView::from(&pyo3::types::PyBytes::new(py, &[]));
        }
        if levels.is_null() || count > isize::MAX as usize / core::mem::size_of::<L2Level>() {
            return Err(pyo3::exceptions::PyValueError::new_err("invalid L2 view"));
        }
        let bytes = count * core::mem::size_of::<L2Level>();
        // SAFETY: The caller guarantees `levels` points to `count` live L2Level values for the
        // lifetime of the returned view; the Python buffer is explicitly read-only.
        let ptr = unsafe {
            pyo3::ffi::PyMemoryView_FromMemory(
                levels.cast_mut().cast::<core::ffi::c_char>(),
                bytes as isize,
                pyo3::ffi::PyBUF_READ,
            )
        };
        // SAFETY: CPython returns an owned memoryview pointer or null with an exception set.
        unsafe {
            let view: Bound<'py, PyMemoryView> = Bound::from_owned_ptr_or_err(py, ptr)?
                .downcast_into::<PyMemoryView>()
                .map_err(PyErr::from)?;
            Ok(view)
        }
    }

    /// Registers the Python research module.  The Rust engine can still feed the native ABI and
    /// Python receives a read-only snapshot; no Python object is touched in the matching hot path.
    #[pymodule]
    pub fn strategy_abi(_py: Python<'_>, module: &Bound<'_, PyModule>) -> PyResult<()> {
        module.add_class::<PythonL2View>()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_ring_preserves_order_without_allocation() {
        let ring = IntentRing::<4>::new();
        for id in 0..4 {
            assert!(ring
                .try_push(OrderIntent {
                    order_id: id,
                    ..OrderIntent::default()
                })
                .is_ok());
        }
        assert!(ring.try_push(OrderIntent::default()).is_err());
        assert_eq!(ring.len(), 4);
        for id in 0..4 {
            assert_eq!(ring.try_pop().unwrap().order_id, id);
        }
        assert!(ring.try_pop().is_none());
    }
}
