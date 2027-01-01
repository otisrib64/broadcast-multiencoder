//! The few functions of CUDA that the kernels need.
//!
//! They come from the library that the `nvcodec` plugin of GStreamer already loads, which finds
//! the driver at run time. Looking them up by name keeps both optional: without them, pictures
//! are scaled by the processor.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::ptr;
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use gstreamer as gst;
use gstreamer::glib::translate::from_glib_full;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;

/// The layout of a picture is in its memory. This is the public head of `GstCudaMemory`.
#[repr(C)]
struct CudaMemory {
    memory: gst::ffi::GstMemory,
    context: *mut c_void,
    info: gst_video::ffi::GstVideoInfo,
}

/// `GST_MAP_CUDA`: map to an address on the card.
const MAP_CUDA: gst::ffi::GstMapFlags = gst::ffi::GST_MAP_FLAG_LAST << 1;
/// Threads per block. Their number does not change the result.
const BLOCK: [c_uint; 2] = [16, 16];

pub type Address = u64;
type Status = c_int;
type Handle = *mut c_void;

macro_rules! functions {
    ($($library:literal { $($name:ident: fn($($argument:ty),*) $(-> $result:ty)?;)* })*) => {
        #[allow(non_snake_case)]
        struct Functions { $($($name: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*)* }

        impl Functions {
            fn load() -> Result<Self> {
                $(let library = open_library($library)?;
                $(
                    let name = concat!(stringify!($name), "\0");
                    // SAFETY: the library stays loaded, and the type is the one in its header.
                    #[allow(non_snake_case)]
                    let $name = unsafe {
                        let address = libc::dlsym(library, name.as_ptr().cast());
                        ensure!(!address.is_null(), "no function {}", stringify!($name));
                        std::mem::transmute::<Handle, unsafe extern "C" fn($($argument),*) $(-> $result)?>(address)
                    };
                )*)*
                Ok(Self { $($($name,)*)* })
            }
        }
    };
}

functions! {
    c"libgstcuda-1.0.so.0" {
        gst_cuda_context_push: fn(Handle) -> c_int;
        gst_cuda_context_pop: fn(*mut Handle) -> c_int;
        gst_cuda_buffer_pool_new: fn(Handle) -> *mut gst::ffi::GstBufferPool;
        gst_buffer_pool_config_get_cuda_stream: fn(*mut gst::ffi::GstStructure) -> Handle;
        gst_buffer_pool_config_set_cuda_stream: fn(*mut gst::ffi::GstStructure, Handle);
        gst_cuda_stream_unref: fn(Handle);
        gst_cuda_stream_get_handle: fn(Handle) -> Handle;
        gst_cuda_memory_get_stream: fn(*mut gst::ffi::GstMemory) -> Handle;
        gst_is_cuda_memory: fn(*mut gst::ffi::GstMemory) -> c_int;
        CuModuleLoadData: fn(*mut Handle, *const c_void) -> Status;
        CuModuleUnload: fn(Handle) -> Status;
        CuModuleGetFunction: fn(*mut Handle, Handle, *const c_char) -> Status;
        CuMemAlloc: fn(*mut Address, c_uint) -> Status;
        CuMemcpyHtoD: fn(Address, *const c_void, usize) -> Status;
        CuMemFree: fn(Address) -> Status;
        CuEventCreate: fn(*mut Handle, c_uint) -> Status;
        CuEventRecord: fn(Handle, Handle) -> Status;
        CuEventDestroy: fn(Handle) -> Status;
        CuStreamSynchronize: fn(Handle) -> Status;
        CuLaunchKernel: fn(Handle, c_uint, c_uint, c_uint, c_uint, c_uint, c_uint, c_uint, Handle, *mut Handle, *mut Handle) -> Status;
    }
    c"libcuda.so.1" {
        cuStreamWaitEvent: fn(Handle, Handle, c_uint) -> Status;
    }
}

fn open_library(name: &CStr) -> Result<Handle> {
    // SAFETY: `name` is a C string, and these libraries are already part of the process.
    let library = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    ensure!(!library.is_null(), "cannot load {name:?}");
    Ok(library)
}

fn check(what: &str, status: Status) -> Result<()> {
    ensure!(status == 0, "{what} failed with CUDA error {status}");
    Ok(())
}

/// The compiled kernels in the context of the card.
pub struct Kernels {
    functions: Functions,
    context: gst::glib::Object,
    module: Handle,
    scale: Handle,
}

// SAFETY: CUDA functions may be called from any thread that made the context current, which
// `in_context` does. The handles do not change after creation.
unsafe impl Send for Kernels {}
unsafe impl Sync for Kernels {}

impl Kernels {
    /// `context` is a `GstCudaContext`.
    pub fn load(context: gst::glib::Object) -> Result<Arc<Self>> {
        const SOURCE: &str = concat!(include_str!("kernels.ptx"), "\0");
        let mut kernels = Self {
            functions: Functions::load()?,
            context,
            module: ptr::null_mut(),
            scale: ptr::null_mut(),
        };
        let (mut module, mut scale) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: the source is text that ends in zero, and the results are valid for writes.
        kernels.in_context(|f| unsafe {
            let loaded = (f.CuModuleLoadData)(&mut module, SOURCE.as_ptr().cast());
            check("loading the kernels", loaded)?;
            let found = (f.CuModuleGetFunction)(&mut scale, module, c"scale".as_ptr());
            check("finding a kernel", found)
        })?;
        kernels.module = module;
        kernels.scale = scale;
        Ok(Arc::new(kernels))
    }

    fn in_context<T>(&self, run: impl FnOnce(&Functions) -> Result<T>) -> Result<T> {
        let f = &self.functions;
        // SAFETY: `context` is a live `GstCudaContext`. Each push has its pop.
        unsafe {
            let context = self.context.as_ptr().cast();
            ensure!((f.gst_cuda_context_push)(context) != 0, "no CUDA context");
            let result = run(f);
            (f.gst_cuda_context_pop)(ptr::null_mut());
            result
        }
    }

    /// Copies numbers to the card.
    pub fn table(self: &Arc<Self>, values: &[i32]) -> Result<Table> {
        let size = size_of_val(values);
        let mut address = 0;
        // SAFETY: the allocation has the size of what is copied into it.
        self.in_context(|f| unsafe {
            let allocated = (f.CuMemAlloc)(&mut address, c_uint::try_from(size)?);
            check("allocating a table", allocated)?;
            let copied = (f.CuMemcpyHtoD)(address, values.as_ptr().cast(), size);
            check("copying a table", copied).inspect_err(|_| {
                (f.CuMemFree)(address);
            })
        })?;
        Ok(Table {
            kernels: self.clone(),
            address,
        })
    }

    pub fn event(self: &Arc<Self>) -> Result<Event> {
        let mut handle = ptr::null_mut();
        // SAFETY: the result is valid for writes. Zero asks for a plain event.
        self.in_context(|f| unsafe { check("an event", (f.CuEventCreate)(&mut handle, 0)) })?;
        Ok(Event {
            kernels: self.clone(),
            handle,
        })
    }

    pub fn pool(&self) -> Result<gst::BufferPool> {
        // SAFETY: returns a new pool that belongs to the caller.
        let pool: Option<gst::BufferPool> = unsafe {
            let context = self.context.as_ptr().cast();
            from_glib_full((self.functions.gst_cuda_buffer_pool_new)(context))
        };
        pool.context("create a pool on the card")
    }

    /// The queue of work (CUDA stream) in which the buffers of a pool are used.
    pub fn queue_of(self: &Arc<Self>, config: &mut gst::BufferPoolConfig) -> Option<Queue> {
        // SAFETY: returns a new reference or null.
        let stream =
            unsafe { (self.functions.gst_buffer_pool_config_get_cuda_stream)(config_ptr(config)) };
        (!stream.is_null()).then(|| Queue {
            kernels: self.clone(),
            stream,
        })
    }

    /// Runs `scale` once per plane. `planes` gives the size and the other arguments of each.
    pub fn scale(
        &self,
        input: &gst::BufferRef,
        output: &mut gst::BufferRef,
        planes: &[PlaneScale],
        scaled: &Event,
    ) -> Result<()> {
        let input = Picture::map(&self.functions, input, gst::ffi::GST_MAP_READ)?;
        let output = Picture::map(&self.functions, output, gst::ffi::GST_MAP_WRITE)?;
        // The queue of the input also holds the next use of its memory, by the decoder, which
        // must come after this one. The queue of the output gets to wait for the result.
        let queue = if input.queue.is_null() {
            output.queue
        } else {
            input.queue
        };
        self.in_context(|f| {
            for (index, plane) in planes.iter().enumerate() {
                let (mut from, mut from_pitch) = input.plane(index);
                let (mut to, mut to_pitch) = output.plane(index);
                let mut p = *plane;
                let mut arguments: [Handle; 14] = [
                    (&raw mut from).cast(),
                    (&raw mut from_pitch).cast(),
                    (&raw mut to).cast(),
                    (&raw mut to_pitch).cast(),
                    (&raw mut p.width).cast(),
                    (&raw mut p.height).cast(),
                    (&raw mut p.step).cast(),
                    (&raw mut p.taps_x).cast(),
                    (&raw mut p.first_x).cast(),
                    (&raw mut p.weight_x).cast(),
                    (&raw mut p.taps_y).cast(),
                    (&raw mut p.first_y).cast(),
                    (&raw mut p.weight_y).cast(),
                    (&raw mut p.rows_first).cast(),
                ];
                let blocks = [p.width, p.height].map(|size| size.unsigned_abs());
                // SAFETY: the arguments have the number and types that `kernels.c` declares.
                let launched = unsafe {
                    (f.CuLaunchKernel)(
                        self.scale,
                        blocks[0].div_ceil(BLOCK[0]),
                        blocks[1].div_ceil(BLOCK[1]),
                        1,
                        BLOCK[0],
                        BLOCK[1],
                        1,
                        0,
                        queue,
                        arguments.as_mut_ptr(),
                        ptr::null_mut(),
                    )
                };
                check("scaling", launched)?;
            }
            // SAFETY: the event and both queues belong to this context.
            unsafe {
                if input.queue.is_null() || output.queue.is_null() {
                    return check("waiting for the scaler", (f.CuStreamSynchronize)(queue));
                }
                if input.queue == output.queue {
                    return Ok(());
                }
                check("marking", (f.CuEventRecord)(scaled.handle, queue))?;
                let waits = (f.cuStreamWaitEvent)(output.queue, scaled.handle, 0);
                check("ordering", waits)
            }
        })
    }
}

impl Drop for Kernels {
    fn drop(&mut self) {
        // SAFETY: nothing else uses the module: what does holds a reference to `self`.
        let _ = self.in_context(|f| check("unloading", unsafe { (f.CuModuleUnload)(self.module) }));
    }
}

/// The arguments of the kernel `scale` that stay the same for all pictures.
#[derive(Clone, Copy)]
pub struct PlaneScale {
    pub width: c_int,
    pub height: c_int,
    pub step: c_int,
    pub taps_x: c_int,
    pub first_x: Address,
    pub weight_x: Address,
    pub taps_y: c_int,
    pub first_y: Address,
    pub weight_y: Address,
    pub rows_first: c_int,
}

/// Numbers in the memory of the card.
pub struct Table {
    kernels: Arc<Kernels>,
    pub address: Address,
}

impl Drop for Table {
    fn drop(&mut self) {
        let freed = |f: &Functions| check("freeing", unsafe { (f.CuMemFree)(self.address) });
        let _ = self.kernels.in_context(freed);
    }
}

/// A point in a queue that another queue can wait for.
pub struct Event {
    kernels: Arc<Kernels>,
    handle: Handle,
}

// SAFETY: see `Kernels`.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Drop for Event {
    fn drop(&mut self) {
        let destroyed =
            |f: &Functions| check("freeing", unsafe { (f.CuEventDestroy)(self.handle) });
        let _ = self.kernels.in_context(destroyed);
    }
}

/// A reference to a `GstCudaStream`.
pub struct Queue {
    kernels: Arc<Kernels>,
    stream: Handle,
}

// SAFETY: the reference count of a `GstCudaStream` is atomic.
unsafe impl Send for Queue {}
unsafe impl Sync for Queue {}

impl Queue {
    pub fn assign_to(&self, config: &mut gst::BufferPoolConfig) {
        let functions = &self.kernels.functions;
        // SAFETY: the pool configuration takes its own reference.
        unsafe {
            (functions.gst_buffer_pool_config_set_cuda_stream)(config_ptr(config), self.stream)
        }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: gives back the reference that `queue_of` received.
        unsafe { (self.kernels.functions.gst_cuda_stream_unref)(self.stream) }
    }
}

fn config_ptr(config: &mut gst::BufferPoolConfig) -> *mut gst::ffi::GstStructure {
    let structure: &mut gst::StructureRef = config.as_mut();
    structure.as_mut_ptr()
}

/// A picture on the card that is mapped for the length of this value.
struct Picture {
    memory: *mut gst::ffi::GstMemory,
    map: gst::ffi::GstMapInfo,
    queue: Handle,
}

impl Picture {
    fn map(f: &Functions, buffer: &gst::BufferRef, access: gst::ffi::GstMapFlags) -> Result<Self> {
        ensure!(buffer.n_memory() == 1, "a picture in several pieces");
        // SAFETY: the buffer outlives this value in `scale`. The memory type is checked before use.
        unsafe {
            let memory = gst::ffi::gst_buffer_peek_memory(buffer.as_mut_ptr(), 0);
            ensure!(
                (f.gst_is_cuda_memory)(memory) != 0,
                "a picture off the card"
            );
            let mut map = std::mem::zeroed();
            let mapped = gst::ffi::gst_memory_map(memory, &mut map, access | MAP_CUDA);
            ensure!(mapped != 0, "cannot map a picture on the card");
            let stream = (f.gst_cuda_memory_get_stream)(memory);
            let queue = if stream.is_null() {
                ptr::null_mut()
            } else {
                (f.gst_cuda_stream_get_handle)(stream)
            };
            Ok(Self { memory, map, queue })
        }
    }

    /// Address and bytes per line.
    fn plane(&self, index: usize) -> (Address, c_int) {
        // SAFETY: `map` checked the type of the memory.
        let info = unsafe { &(*self.memory.cast::<CudaMemory>()).info };
        (
            self.map.data as Address + info.offset[index] as Address,
            info.stride[index],
        )
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: undoes the mapping of `map`.
        unsafe { gst::ffi::gst_memory_unmap(self.memory, &mut self.map) }
    }
}
