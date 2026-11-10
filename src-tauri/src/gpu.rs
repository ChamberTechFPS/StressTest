//! Offscreen renderer shared by the benchmark and the GPU stability load, plus the game-style
//! simulation that feeds it.
//!
//! Everything renders to a fixed 1920x1080 texture and never touches the screen, so the
//! monitor's resolution, refresh rate, V-Sync, G-Sync and frame caps cannot change the result.

use crate::stress::{fold, splitmix, Stress};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const W: u32 = 1920;
pub const H: u32 = 1080;
pub const MAX_DRAWS: usize = 4000;
const GPU_TIMEOUT: Duration = Duration::from_secs(30);

const SHADER: &str = r#"
struct U { cam: vec4<f32>, params: vec4<f32> }; // params: time, shading load, aspect, unused
@group(0) @binding(0) var<uniform> u: U;

fn hash2(p: vec2<f32>) -> f32 { return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453); }
fn noise(p: vec2<f32>) -> f32 {
  let i = floor(p); let f = fract(p); let s = f * f * (3.0 - 2.0 * f);
  return mix(mix(hash2(i), hash2(i + vec2<f32>(1.0, 0.0)), s.x),
             mix(hash2(i + vec2<f32>(0.0, 1.0)), hash2(i + vec2<f32>(1.0, 1.0)), s.x), s.y);
}

@vertex fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
  let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
  return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

// Background: domain-warped noise. `load` sets how many warp steps each pixel pays for.
@fragment fn fs_full(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
  var q = pos.xy / 270.0 + vec2<f32>(u.params.x * 0.05, 0.0);
  var acc = 0.0;
  let n = i32(u.params.y);
  for (var k = 0; k < n; k++) {
    let w = vec2<f32>(noise(q + vec2<f32>(1.7, 9.2)), noise(q + vec2<f32>(8.3, 2.8)));
    q = q * 1.07 + w * 0.6;
    acc += noise(q);
  }
  let v = acc / f32(max(n, 1));
  return vec4<f32>(0.10 + 0.25 * v, 0.07 + 0.12 * v, 0.16 + 0.5 * v, 1.0);
}

struct VOut { @builtin(position) clip: vec4<f32>, @location(0) color: vec3<f32>, @location(1) normal: vec3<f32> };

@vertex fn vs_cube(@builtin(vertex_index) vi: u32, @location(0) pos_scale: vec4<f32>, @location(1) color: vec4<f32>) -> VOut {
  var corners = array<vec2<f32>, 6>(vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
                                    vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0));
  let face = vi / 6u; let c = corners[vi % 6u];
  let s = f32(face % 2u) * 2.0 - 1.0;
  var p: vec3<f32>; var n: vec3<f32>;
  if (face / 2u == 0u) { p = vec3<f32>(s, c.x, c.y); n = vec3<f32>(s, 0.0, 0.0); }
  else if (face / 2u == 1u) { p = vec3<f32>(c.x, s, c.y); n = vec3<f32>(0.0, s, 0.0); }
  else { p = vec3<f32>(c.x, c.y, s); n = vec3<f32>(0.0, 0.0, s); }
  let w = pos_scale.xyz + p * pos_scale.w - u.cam.xyz;
  var o: VOut;
  o.clip = vec4<f32>(w.x * 1.6 / u.params.z, w.y * 1.6, (w.z - 0.1) * (300.0 / 299.9), w.z);
  o.color = color.rgb; o.normal = n;
  return o;
}

@fragment fn fs_cube(i: VOut) -> @location(0) vec4<f32> {
  let l = 0.35 + 0.65 * max(dot(i.normal, normalize(vec3<f32>(0.4, 0.8, -0.45))), 0.0);
  return vec4<f32>(i.color * l, 1.0);
}
"#;

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    target: wgpu::Texture,
    view: wgpu::TextureView,
    depth: wgpu::TextureView,
    uniform: wgpu::Buffer,
    instances: wgpu::Buffer,
    bind: wgpu::BindGroup,
    full: wgpu::RenderPipeline,
    cubes: wgpu::RenderPipeline,
    readback: wgpu::Buffer,
    pending: VecDeque<wgpu::SubmissionIndex>,
    error: Arc<Mutex<Option<String>>>,
    pub name: String,
    pub backend: String,
    pub driver: String,
    /// True when Windows fell back to a CPU renderer (no working graphics driver).
    pub software: bool,
}

impl Gpu {
    pub fn new() -> Result<Gpu, String> {
        use wgpu::*;
        let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
        let ask = |fallback| {
            pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
                power_preference: PowerPreference::HighPerformance,
                force_fallback_adapter: fallback,
                ..Default::default()
            }))
        };
        let adapter = ask(false).or_else(|_| ask(true)).map_err(|e| format!("No graphics card found ({e})"))?;
        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .map_err(|e| format!("Could not start the graphics card ({e})"))?;

        let error = Arc::new(Mutex::new(None));
        let e2 = error.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            e2.lock().unwrap().get_or_insert(e.to_string());
        }));
        let e3 = error.clone();
        device.set_device_lost_callback(move |_, msg| {
            e3.lock().unwrap().get_or_insert(format!("graphics driver stopped responding: {msg}"));
        });

        let size = Extent3d { width: W, height: H, depth_or_array_layers: 1 };
        let tex = |format, usage| {
            device.create_texture(&TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let target = tex(TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC);
        let depth_tex = tex(TextureFormat::Depth32Float, TextureUsages::RENDER_ATTACHMENT);
        let buf = |size, usage| device.create_buffer(&BufferDescriptor { label: None, size, usage, mapped_at_creation: false });
        let uniform = buf(32, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
        let instances = buf(MAX_DRAWS as u64 * 32, BufferUsages::VERTEX | BufferUsages::COPY_DST);
        let readback = buf((W * H * 4) as u64, BufferUsages::MAP_READ | BufferUsages::COPY_DST);

        let layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::VERTEX_FRAGMENT,
                ty: BindingType::Buffer { ty: BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }],
        });
        let bind = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }],
        });
        let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let module = device.create_shader_module(ShaderModuleDescriptor { label: None, source: ShaderSource::Wgsl(SHADER.into()) });
        let inst_layout = VertexBufferLayout {
            array_stride: 32,
            step_mode: VertexStepMode::Instance,
            attributes: &vertex_attr_array![0 => Float32x4, 1 => Float32x4],
        };
        let pipeline = |vs: &str, fs: &str, buffers: &[Option<VertexBufferLayout>], depth_write| {
            device.create_render_pipeline(&RenderPipelineDescriptor {
                label: None,
                layout: Some(&pl),
                vertex: VertexState { module: &module, entry_point: Some(vs), compilation_options: Default::default(), buffers },
                primitive: PrimitiveState::default(),
                depth_stencil: Some(DepthStencilState {
                    format: TextureFormat::Depth32Float,
                    depth_write_enabled: Some(depth_write),
                    depth_compare: Some(if depth_write { CompareFunction::Less } else { CompareFunction::Always }),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: MultisampleState::default(),
                fragment: Some(FragmentState {
                    module: &module,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(TextureFormat::Rgba8Unorm.into())],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let full = pipeline("vs_full", "fs_full", &[], false);
        let cubes = pipeline("vs_cube", "fs_cube", &[Some(inst_layout)], true);

        let gpu = Gpu {
            view: target.create_view(&Default::default()),
            depth: depth_tex.create_view(&Default::default()),
            target,
            uniform,
            instances,
            bind,
            full,
            cubes,
            readback,
            pending: VecDeque::new(),
            error,
            name: info.name.clone(),
            backend: format!("{:?}", info.backend),
            driver: info.driver_info.clone(),
            software: info.device_type == DeviceType::Cpu,
            device,
            queue,
        };
        gpu.check()?;
        Ok(gpu)
    }

    fn check(&self) -> Result<(), String> {
        match self.error.lock().unwrap().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn wait(&self, index: Option<wgpu::SubmissionIndex>) -> Result<(), String> {
        self.device
            .poll(wgpu::PollType::Wait { submission_index: index, timeout: Some(GPU_TIMEOUT) })
            .map_err(|e| format!("graphics card stopped responding ({e})"))?;
        self.check()
    }

    /// Finishes every frame still queued on the GPU.
    pub fn flush(&mut self) -> Result<(), String> {
        self.pending.clear();
        self.wait(None)
    }

    /// Renders one frame. `frame` alone decides the camera and animation, so the same number
    /// always draws the same picture. With `hash` the finished image is read back and digested.
    pub fn frame(&mut self, frame: u32, load: u32, inst: &[[f32; 8]], hash: bool) -> Result<Option<u64>, String> {
        use wgpu::*;
        let t = frame as f32 / 60.0;
        let u: [f32; 8] = [(t * 0.5).sin() * 4.0, (t * 0.35).cos() * 2.5, 0.0, 0.0, t, load as f32, W as f32 / H as f32, 0.0];
        self.queue.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&u));
        let draws = inst.len().min(MAX_DRAWS);
        if draws > 0 {
            self.queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(&inst[..draws]));
        }
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &self.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
                })],
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &self.depth,
                    depth_ops: Some(Operations { load: LoadOp::Clear(1.0), store: StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_bind_group(0, &self.bind, &[]);
            pass.set_pipeline(&self.full);
            pass.draw(0..3, 0..1);
            pass.set_pipeline(&self.cubes);
            pass.set_vertex_buffer(0, self.instances.slice(..));
            // One draw call per object on purpose: games pay this driver cost, instancing would hide it.
            for i in 0..draws as u32 {
                pass.draw(0..36, i..i + 1);
            }
        }
        if hash {
            enc.copy_texture_to_buffer(
                self.target.as_image_copy(),
                TexelCopyBufferInfo {
                    buffer: &self.readback,
                    layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W * 4), rows_per_image: None },
                },
                Extent3d { width: W, height: H, depth_or_array_layers: 1 },
            );
        }
        let index = self.queue.submit([enc.finish()]);
        if !hash {
            // Let the CPU run two frames ahead of the GPU, like a game's render queue.
            self.pending.push_back(index);
            if self.pending.len() > 2 {
                let oldest = self.pending.pop_front();
                self.wait(oldest)?;
            }
            return Ok(None);
        }
        self.pending.clear();
        let slice = self.readback.slice(..);
        slice.map_async(MapMode::Read, |_| {});
        self.wait(Some(index))?;
        let digest = {
            let data = slice.get_mapped_range().map_err(|e| format!("could not read the rendered image ({e})"))?;
            data.chunks_exact(8).fold(0u64, |h, c| fold(h, u64::from_le_bytes(c.try_into().unwrap())))
        };
        self.readback.unmap();
        Ok(Some(digest))
    }
}

/// Game-style world update: many small heap objects visited in an order the CPU cannot predict.
/// The working set is far larger than the cache, so memory latency and single-thread speed
/// decide how fast it runs, the same things that set frame-time lows in real games.
#[repr(C)]
struct Entity {
    pos: [f32; 3],
    vel: [f32; 3],
    target: u32,
    hits: u32,
    cold: [u64; 28],
}

pub struct Sim {
    ents: Vec<Box<Entity>>,
    order: Vec<u32>,
    cursor: usize,
    grid: Vec<u32>,
}

const LO: [f32; 3] = [-60.0, -34.0, 12.0];
const HI: [f32; 3] = [60.0, 34.0, 260.0];

impl Sim {
    pub fn new(count: usize) -> Sim {
        let mut st = 0xC0FF_EE00_1234_5678u64;
        let mut unit = move || (splitmix(&mut st) >> 40) as f32 / (1u64 << 24) as f32;
        let mut ents: Vec<Box<Entity>> = (0..count)
            .map(|_| {
                let mut pos = [0.0; 3];
                for a in 0..3 {
                    pos[a] = LO[a] + (HI[a] - LO[a]) * unit();
                }
                Box::new(Entity { pos, vel: [0.0; 3], target: (unit() * count as f32) as u32 % count as u32, hits: 0, cold: [1; 28] })
            })
            .collect();
        // Shuffle so neighbours in the list are far apart in memory.
        let mut st2 = 0x0BAD_5EED_0BAD_5EEDu64;
        let mut order: Vec<u32> = (0..count as u32).collect();
        for i in (1..count).rev() {
            let j = (splitmix(&mut st2) % (i as u64 + 1)) as usize;
            ents.swap(i, j);
            let k = (splitmix(&mut st2) % (i as u64 + 1)) as usize;
            order.swap(i, k);
        }
        Sim { ents, order, cursor: 0, grid: vec![0; 1 << 16] }
    }

    /// Updates the next `updates` entities and returns a checksum of the work.
    pub fn tick(&mut self, updates: usize) -> u64 {
        let n = self.ents.len();
        let mut sum = 0u64;
        for k in 0..updates {
            let i = self.order[self.cursor] as usize;
            self.cursor = (self.cursor + 1) % n;
            let t = self.ents[i].target as usize;
            let (tp, tc) = (self.ents[t].pos, self.ents[t].cold[3]);
            let e = &mut *self.ents[i];
            for a in 0..3 {
                e.vel[a] = (e.vel[a] + (tp[a] - e.pos[a]) * 0.02) * 0.98;
                e.pos[a] += e.vel[a] * 0.016;
                if e.pos[a] < LO[a] || e.pos[a] > HI[a] {
                    e.pos[a] = e.pos[a].clamp(LO[a], HI[a]);
                    e.vel[a] = -e.vel[a];
                }
            }
            let slot = 4 + (k & 15);
            e.cold[slot] = e.cold[slot].wrapping_add(tc ^ k as u64);
            let cell = ((e.pos[0] as i32 & 0xFF) << 8 | (e.pos[2] as i32 & 0xFF)) as usize;
            self.grid[cell] = self.grid[cell].wrapping_add(1);
            e.hits = self.grid[cell];
            sum = sum.wrapping_add(e.cold[slot]).wrapping_add(e.hits as u64);
        }
        sum
    }

    /// Position, size and colour for the first `n` entities.
    pub fn instances(&self, n: usize, out: &mut Vec<[f32; 8]>) {
        out.clear();
        out.extend(self.ents.iter().take(n).enumerate().map(|(i, e)| {
            let c = i as f32 * 0.37;
            [e.pos[0], e.pos[1], e.pos[2], 0.9, 0.55 + 0.45 * c.sin(), 0.45 + 0.3 * (c * 1.3).cos(), 0.98, 1.0]
        }));
    }
}

/// GPU stability load: full-load rendering where one frame in every loop is read back and must
/// be bit-identical each time. A changed pixel is an artifact, a stall is a driver crash.
pub struct GpuStress {
    pub active: AtomicBool,
    pub frames: AtomicU64,
    pub checks: AtomicU64,
    pub fps: AtomicU32,
    /// Percent of full load, 10-100. Below 100 the card rests between frames.
    pub duty: AtomicU32,
    stop: AtomicBool,
}

const LOOP: u32 = 48;
pub const STRESS_LOAD: u32 = 40;

impl GpuStress {
    /// Returns the load, the card's name and whether it is a software renderer. Errors with a
    /// reason when this PC has no usable graphics card.
    pub fn start(stress: Arc<Stress>) -> Result<(Arc<GpuStress>, String, bool), String> {
        let mut gpu = Gpu::new()?;
        let (name, software) = (gpu.name.clone(), gpu.software);
        let me = Arc::new(GpuStress {
            active: AtomicBool::new(false),
            frames: AtomicU64::new(0),
            checks: AtomicU64::new(0),
            fps: AtomicU32::new(0),
            duty: AtomicU32::new(100),
            stop: AtomicBool::new(false),
        });
        let me2 = me.clone();
        std::thread::spawn(move || {
            let mut inst = Vec::new();
            Sim::new(20_000).instances(600, &mut inst);
            let (mut reference, mut i, mut mark, mut since) = (None, 0u32, Instant::now(), 0u32);
            while !me2.stop.load(Relaxed) {
                if !me2.active.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                    (mark, since) = (Instant::now(), 0);
                    continue;
                }
                let check = i % LOOP == 0;
                let began = Instant::now();
                match gpu.frame(i % LOOP, STRESS_LOAD, &inst, check) {
                    Ok(Some(digest)) => {
                        me2.checks.fetch_add(1, Relaxed);
                        if *reference.get_or_insert(digest) != digest {
                            stress.fault("Graphics card", "A rendered frame came back with wrong pixels (artifact)".into());
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        stress.fault("Graphics card", format!("Rendering failed: {e}"));
                        return;
                    }
                }
                let duty = me2.duty.load(Relaxed).clamp(10, 100);
                if duty < 100 {
                    std::thread::sleep(began.elapsed().mul_f64((100 - duty) as f64 / duty as f64));
                }
                i = i.wrapping_add(1);
                since += 1;
                me2.frames.fetch_add(1, Relaxed);
                if mark.elapsed() >= Duration::from_secs(1) {
                    me2.fps.store((since as f32 / mark.elapsed().as_secs_f32()).to_bits(), Relaxed);
                    (mark, since) = (Instant::now(), 0);
                }
            }
        });
        Ok((me, name, software))
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_is_deterministic() {
        let (mut a, mut b) = (Sim::new(50_000), Sim::new(50_000));
        assert_eq!(a.tick(120_000), b.tick(120_000));
    }

    /// Needs a GPU (or a software adapter). The same frame number must hash the same every
    /// time, and a different frame must not.
    #[test]
    fn same_frame_renders_identically() {
        let Ok(mut gpu) = Gpu::new() else { return eprintln!("no adapter, skipped") };
        let mut inst = Vec::new();
        Sim::new(5_000).instances(500, &mut inst);
        let a = gpu.frame(7, 4, &inst, true).unwrap();
        gpu.frame(8, 4, &inst, false).unwrap();
        let b = gpu.frame(7, 4, &inst, true).unwrap();
        let c = gpu.frame(9, 4, &inst, true).unwrap();
        println!("{} via {}: {a:x?}", gpu.name, gpu.backend);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }
}
