//! The few functions of CUDA that the kernels need.
//!
//! They come from the library that the `nvcodec` plugin of GStreamer already loads, which finds
//! the driver at run time. Looking them up by name keeps both optional: without them, pictures
//! are scaled by the processor.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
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
/// `GST_CUDA_MEMORY_TRANSFER_NEED_SYNC`: work on this memory may still be running.
const NEED_SYNC: u32 = gst::ffi::GST_MEMORY_FLAG_LAST << 2;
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
        gst_cuda_stream_new: fn(Handle) -> Handle;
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
    /// A `GstCudaStream`: the queue of the decoders and of the kernels. Encoders have their
    /// own, so that a slow one cannot hold up the input.
    queue: Handle,
    module: Handle,
    scale: Handle,
    deinterlace: Handle,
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
            queue: ptr::null_mut(),
            module: ptr::null_mut(),
            scale: ptr::null_mut(),
            deinterlace: ptr::null_mut(),
        };
        // SAFETY: the context is alive. `drop` gives the reference back.
        kernels.queue =
            unsafe { (kernels.functions.gst_cuda_stream_new)(kernels.context.as_ptr().cast()) };
        ensure!(!kernels.queue.is_null(), "no queue on the card");
        let mut module = ptr::null_mut();
        // SAFETY: the source is text that ends in zero, and the result is valid for writes.
        kernels.in_context(|f| unsafe {
            let loaded = (f.CuModuleLoadData)(&mut module, SOURCE.as_ptr().cast());
            check("loading the kernels", loaded)
        })?;
        kernels.module = module;
        kernels.scale = kernels.find(c"scale")?;
        kernels.deinterlace = kernels.find(c"deinterlace")?;
        Ok(Arc::new(kernels))
    }

    fn find(&self, name: &CStr) -> Result<Handle> {
        let mut kernel = ptr::null_mut();
        // SAFETY: `name` is a C string, and the result is valid for writes.
        self.in_context(|f| unsafe {
            let found = (f.CuModuleGetFunction)(&mut kernel, self.module, name.as_ptr());
            check("finding a kernel", found)
        })?;
        Ok(kernel)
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

    /// A pool on the card for pictures of `caps`. `limits` are its fewest and most buffers.
    pub fn pool(&self, caps: &gst::CapsRef, limits: (u32, u32)) -> Result<Pool> {
        // SAFETY: returns a new pool that belongs to the caller.
        let pool: Option<gst::BufferPool> = unsafe {
            let context = self.context.as_ptr().cast();
            from_glib_full((self.functions.gst_cuda_buffer_pool_new)(context))
        };
        let pool = pool.context("create a pool on the card")?;
        let size = configure(&pool, caps, limits, |config| {
            let structure: &mut gst::StructureRef = config.as_mut();
            // SAFETY: both are valid, and the configuration takes its own reference.
            unsafe {
                let set_queue = self.functions.gst_buffer_pool_config_set_cuda_stream;
                set_queue(structure.as_mut_ptr(), self.queue);
            }
        })?;
        Ok(Pool { pool, size })
    }

    /// Runs `scale` once per plane. `planes` gives the size and the other arguments of each.
    pub fn scale(
        &self,
        input: &gst::BufferRef,
        output: &mut gst::BufferRef,
        planes: &[PlaneScale],
        done: &Event,
    ) -> Result<()> {
        self.run(input, output, done, |f, queue, input, output| {
            for (index, plane) in planes.iter().enumerate() {
                let (mut from, mut from_pitch) = input.plane(index);
                let (mut to, mut to_pitch) = output.plane(index);
                let mut p = *plane;
                let arguments = &mut [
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
                // SAFETY: these are the arguments that `kernels.c` declares.
                unsafe { launch(f, self.scale, [plane.width, plane.height], queue, arguments)? };
            }
            Ok(())
        })
    }

    /// Makes one progressive NV12 picture from the field with lines `parity`, zero being the top.
    pub fn deinterlace(
        &self,
        input: &gst::BufferRef,
        output: &mut gst::BufferRef,
        (width, height): (u32, u32),
        parity: u32,
        done: &Event,
    ) -> Result<()> {
        self.run(input, output, done, |f, queue, input, output| {
            for (index, height) in [height, height.div_ceil(2)].into_iter().enumerate() {
                let (mut from, mut from_pitch) = input.plane(index);
                let (mut to, mut to_pitch) = output.plane(index);
                // Both planes have `width` bytes per line: color has half the pixels, twice.
                let (mut width, mut height) = (width as c_int, height as c_int);
                let mut parity = parity as c_int;
                let size = [width, height];
                let arguments = &mut [
                    (&raw mut from).cast(),
                    (&raw mut from_pitch).cast(),
                    (&raw mut to).cast(),
                    (&raw mut to_pitch).cast(),
                    (&raw mut width).cast(),
                    (&raw mut height).cast(),
                    (&raw mut parity).cast(),
                ];
                // SAFETY: these are the arguments that `kernels.c` declares.
                unsafe { launch(f, self.deinterlace, size, queue, arguments)? };
            }
            Ok(())
        })
    }

    /// Lets `work` queue what reads `input` and writes `output`, and puts it in order with what
    /// else happens to both. `done` is a mark for this purpose that the caller uses again.
    fn run(
        &self,
        input: &gst::BufferRef,
        output: &mut gst::BufferRef,
        done: &Event,
        work: impl FnOnce(&Functions, Handle, &Picture, &Picture) -> Result<()>,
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
            work(f, queue, &input, &output)?;
            // SAFETY: the event and both queues belong to this context.
            unsafe {
                if input.queue.is_null() || output.queue.is_null() {
                    return check("waiting", (f.CuStreamSynchronize)(queue));
                }
                if input.queue == output.queue {
                    return Ok(());
                }
                check("marking", (f.CuEventRecord)(done.handle, queue))?;
                let waits = (f.cuStreamWaitEvent)(output.queue, done.handle, 0);
                check("ordering", waits)
            }
        })
    }
}

/// Queues one run of `kernel` with one thread per element of `size`.
///
/// # Safety
/// `arguments` must point to what the kernel declares, in number, order and type.
unsafe fn launch(
    f: &Functions,
    kernel: Handle,
    size: [c_int; 2],
    queue: Handle,
    arguments: &mut [Handle],
) -> Result<()> {
    let blocks = |index: usize| size[index].unsigned_abs().div_ceil(BLOCK[index]);
    let launched = (f.CuLaunchKernel)(
        kernel,
        blocks(0),
        blocks(1),
        1,
        BLOCK[0],
        BLOCK[1],
        1,
        0,
        queue,
        arguments.as_mut_ptr(),
        ptr::null_mut(),
    );
    check("starting a kernel", launched)
}

impl Drop for Kernels {
    fn drop(&mut self) {
        // SAFETY: nothing else uses the module: what does holds a reference to `self`.
        let _ = self.in_context(|f| check("unloading", unsafe { (f.CuModuleUnload)(self.module) }));
        if !self.queue.is_null() {
            unsafe { (self.functions.gst_cuda_stream_unref)(self.queue) }
        }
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

pub struct Pool {
    pub pool: gst::BufferPool,
    /// Bytes per picture, with the line length that the card wants.
    pub size: u32,
}

/// Prepares a pool for pictures of `caps` and returns the bytes that each takes.
pub fn configure(
    pool: &gst::BufferPool,
    caps: &gst::CapsRef,
    (min, max): (u32, u32),
    adjust: impl FnOnce(&mut gst::BufferPoolConfig),
) -> Result<u32> {
    let size = gst_video::VideoInfo::from_caps(caps)?.size() as u32;
    let mut config = pool.config();
    config.add_option("GstBufferPoolOptionVideoMeta");
    config.set_params(Some(&caps.to_owned()), size, min, max);
    adjust(&mut config);
    pool.set_config(config)?;
    let params = pool.config().params();
    Ok(params.map_or(size, |(_, size, _, _)| size))
}

/// Lets an encoder take pictures that the card is still working on, without a thread that waits.
///
/// An encoder spins until a picture from another queue is complete. Here its queue waits on the
/// card instead. The other way around nothing waits, so an encoder cannot hold up the input.
pub struct Handover {
    kernels: Arc<Kernels>,
    done: Event,
    /// A reference to the `GstCudaStream` of the encoder.
    encoder: Handle,
}

// SAFETY: see `Kernels`. The reference count of a `GstCudaStream` is atomic.
unsafe impl Send for Handover {}

impl Handover {
    /// `offer` is the pool that the encoder offers, which names its queue.
    pub(super) fn new(kernels: &Arc<Kernels>, offer: &gst::BufferPool) -> Result<Self> {
        let mut config = offer.config();
        let structure: &mut gst::StructureRef = config.as_mut();
        // SAFETY: the configuration is valid. Returns a new reference or null.
        let encoder = unsafe {
            let queue_of = kernels.functions.gst_buffer_pool_config_get_cuda_stream;
            queue_of(structure.as_mut_ptr())
        };
        ensure!(!encoder.is_null(), "the encoder has no queue");
        // Cleans up from here on, also when there is no event.
        let done = kernels.event().inspect_err(|_| unsafe {
            (kernels.functions.gst_cuda_stream_unref)(encoder);
        })?;
        Ok(Self {
            kernels: kernels.clone(),
            done,
            encoder,
        })
    }

    /// Call for each picture right before the encoder gets it.
    pub fn order(&self, picture: &gst::BufferRef) -> Result<()> {
        self.kernels.in_context(|f| {
            // SAFETY: the event and both queues belong to this context.
            unsafe {
                let encoder = (f.gst_cuda_stream_get_handle)(self.encoder);
                match queue_of(f, picture) {
                    Some(queue) if queue != encoder => {
                        check("marking", (f.CuEventRecord)(self.done.handle, queue))?;
                        let waits = (f.cuStreamWaitEvent)(encoder, self.done.handle, 0);
                        check("ordering", waits)?;
                        mark_ordered(f, picture);
                    }
                    _ => {}
                }
            }
            Ok(())
        })
    }
}

impl Drop for Handover {
    fn drop(&mut self) {
        // SAFETY: gives back the reference from `new`.
        unsafe { (self.kernels.functions.gst_cuda_stream_unref)(self.encoder) }
    }
}

/// The queue in which a picture is made. None if it is not on the card or needs no order.
fn queue_of(f: &Functions, picture: &gst::BufferRef) -> Option<Handle> {
    // SAFETY: the memory belongs to the picture, and its type is checked before use.
    unsafe {
        let memory = card_memory(f, picture)?;
        let stream = (f.gst_cuda_memory_get_stream)(memory);
        (!stream.is_null()).then(|| (f.gst_cuda_stream_get_handle)(stream))
    }
}

fn card_memory(f: &Functions, picture: &gst::BufferRef) -> Option<*mut gst::ffi::GstMemory> {
    if picture.n_memory() != 1 {
        return None;
    }
    // SAFETY: the buffer has this memory, which lives as long as the buffer.
    unsafe {
        let memory = gst::ffi::gst_buffer_peek_memory(picture.as_mut_ptr(), 0);
        ((f.gst_is_cuda_memory)(memory) != 0).then_some(memory)
    }
}

/// Spares the encoder the wait in `gst_cuda_memory_sync`, which clears the same flag. Everything
/// else that reads these pictures works in their own queue or has its own `Handover`.
fn mark_ordered(f: &Functions, picture: &gst::BufferRef) {
    let Some(memory) = card_memory(f, picture) else {
        return;
    };
    // SAFETY: the flags are an aligned word that lives as long as the memory. Others may change
    // them at the same time. Losing this change to them only brings back the wait.
    unsafe {
        let flags = AtomicU32::from_ptr(&raw mut (*memory).mini_object.flags);
        flags.fetch_and(!NEED_SYNC, Ordering::Relaxed);
    }
}

/// A picture on the card that is mapped for the length of this value.
struct Picture {
    memory: *mut gst::ffi::GstMemory,
    map: gst::ffi::GstMapInfo,
    queue: Handle,
}

impl Picture {
    fn map(f: &Functions, buffer: &gst::BufferRef, access: gst::ffi::GstMapFlags) -> Result<Self> {
        let memory = card_memory(f, buffer).context("a picture off the card")?;
        // SAFETY: the buffer outlives this value in `run`, and its memory is on the card.
        unsafe {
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
