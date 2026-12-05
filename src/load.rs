//! Steady heat for the cooling runs. It must never outlive its supervisor.
#![allow(dead_code)] // until calibration uses it

use crate::hw::Res;
use std::{
    hint::black_box,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Sender},
    },
    thread::{self, JoinHandle, sleep},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, Fxc::D3DCompile, ID3DBlob, ID3DInclude},
            Direct3D11::{
                D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_UNORDERED_ACCESS,
                D3D11_BUFFER_DESC, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_BUFFER_STRUCTURED,
                D3D11_SDK_VERSION, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Buffer, ID3D11ClassLinkage,
                ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11UnorderedAccessView,
            },
            Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory1},
        },
        System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL},
    },
    core::PCSTR,
};

const ONE_SECOND: Duration = Duration::from_secs(1);
/// Multiply-add steps per check of the deadline. Roughly 1 ms on a modern core.
const CPU_CHUNK: u32 = 500_000;
/// Independent lanes, so the loop vectorises and keeps several FP units busy.
const LANES: usize = 32;
/// Thread groups of 64 per dispatch, so the output buffer has 65536 entries.
const GROUPS: u32 = 1024;
const TARGET: Duration = Duration::from_millis(5);
/// Upper bound for calibration, so a broken timer cannot make it loop forever.
const MAX_ITERS: u32 = 1 << 24;

/// Dropping it stops all load.
pub struct Load {
    gate: Arc<Mutex<Gate>>,
    workers: Vec<JoinHandle<()>>,
}

impl Load {
    /// `cpu_threads` 0 means no CPU load. `gpu` is the share of the time that the GPU works, 0-1, so also roughly its share
    /// of the heat. The real watts are in `Snapshot`. Starts with one second on the clock, see `extend`.
    pub fn start(cpu_threads: usize, gpu: f32) -> Res<Self> {
        let gate = Arc::new(Mutex::new(Gate { until: Instant::now() + ONE_SECOND, stopped: None }));
        // Built before the threads start, so an early return from `?` below still joins them in Drop.
        let mut load = Load { gate: Arc::clone(&gate), workers: Vec::new() };
        // The GPU goes first: its setup is slow and must not use up the first second.
        if gpu > 0.0 {
            let (ready, up) = mpsc::channel();
            let gate = Arc::clone(&gate);
            load.workers.push(thread::spawn(move || gpu_worker(&gate, ready, gpu)));
            up.recv().map_err(|_| "GPU thread ended during setup".to_string())??;
        }
        for _ in 0..cpu_threads {
            let gate = Arc::clone(&gate);
            load.workers.push(thread::spawn(move || cpu_worker(&gate)));
        }
        Ok(load)
    }
    /// Allows one more second from now. Call it only right after the temperature limits were checked.
    /// Every load thread stops by itself when the deadline passes.
    /// An error means the load is no longer running as asked, for example after a graphics driver reset.
    pub fn extend(&self) -> Res<()> {
        let mut g = lock(&self.gate);
        if let Some(why) = &g.stopped {
            return Err(why.clone());
        }
        // A thread that panicked never sets `stopped`, so check it here too.
        if self.workers.iter().any(JoinHandle::is_finished) {
            return Err("load thread ended".into());
        }
        g.until = Instant::now() + ONE_SECOND;
        Ok(())
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        // A deadline in the past makes every worker stop at its next check.
        lock(&self.gate).until = Instant::now();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

/// The one deadline, plus the reason the load stopped. Under a lock so `extend` and a worker that
/// has just decided to stop cannot race: once a worker records a stop, `extend` refuses.
struct Gate {
    until: Instant,
    stopped: Option<String>,
}

fn lock(gate: &Mutex<Gate>) -> MutexGuard<'_, Gate> {
    gate.lock().unwrap_or_else(|e| e.into_inner())
}

/// False once the deadline has passed or the load has stopped. The first worker to see that records why.
fn alive(gate: &Mutex<Gate>) -> bool {
    let mut g = lock(gate);
    if g.stopped.is_none() && Instant::now() < g.until {
        return true;
    }
    if g.stopped.is_none() {
        g.stopped = Some("load stopped: deadline passed without extend".into());
    }
    false
}

/// Stops every worker, and makes `extend` return `why`.
fn stop(gate: &Mutex<Gate>, why: String) {
    let mut g = lock(gate);
    if g.stopped.is_none() {
        g.stopped = Some(why);
    }
}

/// Load threads run below normal, so the desktop and the fan control thread win any contention.
fn below_normal() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// Plain `*` and `+` on an array: it vectorises with the SSE2 that every x86-64 CPU has. `f32::mul_add`
/// would call libm without the FMA target feature. The lanes settle near 1.0, so no denormals slow it down.
fn cpu_worker(gate: &Mutex<Gate>) {
    below_normal();
    let mut lanes = [0.5f32; LANES];
    while alive(gate) {
        for _ in 0..CPU_CHUNK {
            for x in &mut lanes {
                *x = *x * 0.9999 + 0.0001;
            }
        }
        black_box(&lanes);
    }
}

const HLSL: &str = r#"
cbuffer Work : register(b0) { uint iters; uint3 pad; }
RWStructuredBuffer<float> outbuf : register(u0);

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    float x = float(id.x & 1023u) * 0.001f + 0.5f;
    for (uint i = 0u; i < iters; i++)
        x = x * 0.9999f + 0.0001f;
    outbuf[id.x] = x;
}
"#;

fn hr(e: windows::core::Error) -> String {
    format!("GPU: {e}")
}

/// Compiles the kernel. Needs no GPU, so the test can check the HLSL on any PC.
fn compile_shader() -> Res<Vec<u8>> {
    unsafe {
        let mut code = None;
        let mut errors = None;
        let r = D3DCompile(
            HLSL.as_ptr().cast(),
            HLSL.len(),
            PCSTR::null(),
            None,
            None::<&ID3DInclude>,
            PCSTR(c"main".as_ptr().cast()),
            PCSTR(c"cs_5_0".as_ptr().cast()),
            0,
            0,
            &mut code as *mut _,
            Some(&mut errors as *mut _),
        );
        if let Err(e) = r {
            let msg = errors.map(|b| blob(&b)).unwrap_or_default();
            return Err(format!("HLSL: {e} {}", String::from_utf8_lossy(&msg)));
        }
        let code = code.ok_or("D3DCompile returned no code")?;
        Ok(blob(&code))
    }
}

/// Copies the bytes out of a D3D blob.
fn blob(b: &ID3DBlob) -> Vec<u8> {
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()).to_vec() }
}

/// The hardware adapter with the most dedicated video memory. Software adapters (WARP) are skipped.
fn best_adapter() -> Res<IDXGIAdapter1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(hr)?;
        let mut best: Option<(usize, IDXGIAdapter1)> = None;
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break };
            let d = adapter.GetDesc1().map_err(hr)?;
            if (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            if best.as_ref().is_none_or(|(mem, _)| d.DedicatedVideoMemory > *mem) {
                best = Some((d.DedicatedVideoMemory, adapter));
            }
        }
        best.map(|(_, a)| a).ok_or_else(|| "no hardware GPU found".to_string())
    }
}

/// One D3D11 device on its own thread. Bindings are set once; each run only changes the constant buffer.
struct Gpu {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    cb: ID3D11Buffer,
    queries: [ID3D11Query; 2],
}

impl Gpu {
    fn new() -> Res<Self> {
        let adapter = best_adapter()?;
        let bytes = compile_shader()?;
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN, // must be unknown when an adapter is given
                HMODULE::default(),
                Default::default(),
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device as *mut _),
                None,
                Some(&mut ctx as *mut _),
            )
            .map_err(hr)?;
            let device = device.ok_or("GPU: no device")?;
            let ctx = ctx.ok_or("GPU: no context")?;

            let mut shader = None;
            device.CreateComputeShader(&bytes, None::<&ID3D11ClassLinkage>, Some(&mut shader as *mut _)).map_err(hr)?;
            let shader: ID3D11ComputeShader = shader.ok_or("GPU: no shader")?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: 16, // constant buffers are whole 16-byte registers
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut cb = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cb as *mut _)).map_err(hr)?;
            let cb: ID3D11Buffer = cb.ok_or("GPU: no constant buffer")?;

            let out_desc = D3D11_BUFFER_DESC {
                ByteWidth: GROUPS * 64 * 4,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: 4,
                ..Default::default()
            };
            let mut out = None;
            device.CreateBuffer(&out_desc, None, Some(&mut out as *mut _)).map_err(hr)?;
            let out: ID3D11Buffer = out.ok_or("GPU: no output buffer")?;
            let mut uav = None;
            device.CreateUnorderedAccessView(&out, None, Some(&mut uav as *mut _)).map_err(hr)?;
            let uavs: [Option<ID3D11UnorderedAccessView>; 1] = [uav];

            let query = || -> Res<ID3D11Query> {
                let mut query = None;
                let qdesc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
                device.CreateQuery(&qdesc, Some(&mut query as *mut _)).map_err(hr)?;
                query.ok_or_else(|| "GPU: no query".into())
            };
            let queries = [query()?, query()?];

            ctx.CSSetShader(&shader, None);
            ctx.CSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
            ctx.CSSetUnorderedAccessViews(0, 1, Some(uavs.as_ptr()), None);
            Ok(Gpu { device, ctx, cb, queries })
        }
    }

    /// Queues one dispatch of `iters` steps per thread, marked by query `q`.
    fn submit(&self, q: usize, iters: u32) {
        unsafe {
            self.ctx.UpdateSubresource(&self.cb, 0, None, (&iters as *const u32).cast(), 0, 0);
            self.ctx.Dispatch(GROUPS, 1, 1);
            self.ctx.End(&self.queries[q]);
            self.ctx.Flush();
        }
    }

    /// Waits for the dispatch marked by query `q`. False means the deadline passed first.
    fn wait(&self, q: usize, gate: &Mutex<Gate>) -> Res<bool> {
        let mut done = 0i32;
        while done == 0 {
            if !alive(gate) {
                return Ok(false);
            }
            sleep(Duration::from_millis(1));
            // S_FALSE (not ready) is a success code, so `done` is the real signal.
            unsafe {
                self.ctx.GetData(
                    &self.queries[q],
                    Some((&mut done as *mut i32).cast()),
                    4,
                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                )
            }
            .map_err(hr)?;
        }
        unsafe { self.device.GetDeviceRemovedReason() }.map_err(hr)?;
        Ok(true)
    }
}

fn gpu_worker(gate: &Mutex<Gate>, ready: Sender<Res<()>>, share: f32) {
    below_normal();
    let gpu = match Gpu::new() {
        Ok(gpu) => {
            lock(gate).until = Instant::now() + ONE_SECOND;
            let _ = ready.send(Ok(()));
            gpu
        }
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    if let Err(e) = gpu_loop(&gpu, gate, share) {
        stop(gate, e);
    }
}

/// The pause after `busy` that makes it this share of the time. Short enough to notice the deadline.
fn rest(busy: Duration, share: f32) -> Duration {
    busy.mul_f32(1.0 / share.clamp(0.05, 1.0) - 1.0).min(Duration::from_millis(200))
}

/// Doubles the work until one dispatch takes about 5 ms, then keeps that count for the rest of the run.
/// Returns the count and how many dispatches ran after that.
fn gpu_loop(gpu: &Gpu, gate: &Mutex<Gate>, share: f32) -> Res<(u32, u32)> {
    let mut iters = 1024;
    // The first dispatch pays for driver warm-up, so its time is not used.
    gpu.submit(0, iters);
    gpu.wait(0, gate)?;
    loop {
        let start = Instant::now();
        gpu.submit(0, iters);
        if !gpu.wait(0, gate)? {
            return Ok((iters, 0));
        }
        if start.elapsed() >= TARGET || iters >= MAX_ITERS {
            break;
        }
        iters *= 2;
    }
    if share < 1.0 {
        // Work and rest in turns of some milliseconds, far too fast for the chip to cool in between.
        for n in 0.. {
            let start = Instant::now();
            gpu.submit(0, iters);
            if !gpu.wait(0, gate)? {
                return Ok((iters, n));
            }
            sleep(rest(start.elapsed(), share));
        }
    }
    // Two in flight, so the GPU never idles between them. Otherwise the heat would depend on `iters`.
    gpu.submit(0, iters);
    let mut n = 1;
    loop {
        gpu.submit(n % 2, iters);
        if !gpu.wait((n + 1) % 2, gate)? {
            return Ok((iters, n as u32 - 1));
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hlsl_compiles() {
        assert!(!compile_shader().unwrap().is_empty());
    }

    #[test]
    fn rest_makes_the_share() {
        let ms = Duration::from_millis;
        assert_eq!(rest(ms(10), 1.0), ms(0));
        assert_eq!(rest(ms(10), 0.5), ms(10));
        assert!(rest(ms(10), 0.4).abs_diff(ms(15)) < ms(1));
        assert_eq!(rest(ms(500), 0.1), ms(200));
    }

    #[test]
    fn no_load_is_fine() {
        Load::start(0, 0.0).unwrap().extend().unwrap();
    }

    #[test]
    fn drop_stops_quickly() {
        let load = Load::start(2, 0.0).unwrap();
        let t = Instant::now();
        drop(load);
        assert!(t.elapsed() < Duration::from_millis(200));
    }

    /// One thread for about 1.8 s. Covers: the deadline stops it, `extend` keeps it going,
    /// and `extend` fails once it has stopped.
    #[test]
    fn stops_without_extend_and_survives_extend() {
        let load = Load::start(1, 0.0).unwrap();
        sleep(Duration::from_millis(500));
        load.extend().unwrap(); // deadline moves to 1.5 s
        sleep(Duration::from_millis(600)); // 1.1 s: past the first second
        assert!(!load.workers[0].is_finished());
        sleep(Duration::from_millis(700)); // 1.8 s: 0.3 s past the deadline
        assert!(load.workers[0].is_finished());
        assert!(load.extend().is_err());
    }

    /// Needs a GPU. Run by hand: `cargo test gpu_dispatch_time -- --ignored --nocapture`. About 1 s of GPU load.
    #[test]
    #[ignore = "needs a GPU; loads it for about 1 s"]
    fn gpu_dispatch_time() {
        let gpu = Gpu::new().unwrap();
        let gate = Mutex::new(Gate { until: Instant::now() + ONE_SECOND, stopped: None });
        let (iters, n) = gpu_loop(&gpu, &gate, 1.0).unwrap();
        println!("GPU: {iters} steps per thread, {n} dispatches");
        assert!(n > 20);
    }
}
