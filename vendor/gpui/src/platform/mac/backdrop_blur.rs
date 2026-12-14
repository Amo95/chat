// Copyright 2022 - 2025 Zed Industries, Inc. (GPUI, Apache-2.0)
//
// Chat: backdrop blur, adapted from Monocode (MIT).
//
// Frosted glass for the Metal renderer. A quad whose border colour is
// `crate::backdrop_blur_marker(sigma)` first blurs what is already drawn
// beneath it: the renderer ends its render pass, copies the region (plus the
// blur's reach) out of the drawable, blurs it with `MPSImageGaussianBlur`,
// writes it back inside the quad's rounded, clipped bounds, then draws the quad
// itself on top as the tint. Textures and kernels are cached and dropped once
// idle, so windows without frosted quads pay nothing.

use crate::{DevicePixels, Quad, Size};
use foreign_types::ForeignTypeRef;
use objc::{
    msg_send,
    rc::StrongPtr,
    runtime::{Class, Object},
    sel, sel_impl,
};
use std::{
    ffi::c_void,
    mem,
    time::{Duration, Instant},
};

// MPSImageGaussianBlur lives in MetalPerformanceShaders.
#[link(name = "MetalPerformanceShaders", kind = "framework")]
unsafe extern "C" {}

/// Textures and kernels unused this long are dropped at the next frame.
const IDLE: Duration = Duration::from_secs(2);
/// Distinct blur radii and region sizes kept at once.
const MAX_CACHED: usize = 4;
/// `MPSImageEdgeModeClamp`: the default zero edge bleeds transparent black
/// into blurs near the window border.
const MPS_EDGE_MODE_CLAMP: usize = 1;

struct Kernel {
    sigma: f32,
    kernel: StrongPtr,
    used: Instant,
}

struct Scratch {
    original: metal::Texture,
    blurred: metal::Texture,
    used: Instant,
}

#[repr(C)]
struct BackdropCompositeParams {
    clip_origin: [f32; 2],
    clip_size: [f32; 2],
    bounds_origin: [f32; 2],
    bounds_size: [f32; 2],
    region_origin: [f32; 2],
    region_size: [f32; 2],
    viewport_size: [f32; 2],
    /// Top left, top right, bottom right, bottom left.
    corner_radii: [f32; 4],
}

pub(crate) struct BackdropBlur {
    pipeline_state: metal::RenderPipelineState,
    kernels: Vec<Kernel>,
    scratch: Vec<Scratch>,
    unavailable: bool,
}

impl BackdropBlur {
    pub(crate) fn new(device: &metal::DeviceRef, library: &metal::LibraryRef) -> Self {
        let vertex_fn = library
            .get_function("backdrop_composite_vertex", None)
            .expect("error locating vertex function");
        let fragment_fn = library
            .get_function("backdrop_composite_fragment", None)
            .expect("error locating fragment function");
        let descriptor = metal::RenderPipelineDescriptor::new();
        descriptor.set_label("backdrop_composite");
        descriptor.set_vertex_function(Some(vertex_fn.as_ref()));
        descriptor.set_fragment_function(Some(fragment_fn.as_ref()));
        let color_attachment = descriptor.color_attachments().object_at(0).unwrap();
        color_attachment.set_pixel_format(metal::MTLPixelFormat::BGRA8Unorm);
        // The composite overwrites its target, mixing the original back in
        // itself for the antialiased rounded edge.
        color_attachment.set_blending_enabled(false);
        let pipeline_state = device
            .new_render_pipeline_state(&descriptor)
            .expect("could not create render pipeline state");
        Self {
            pipeline_state,
            kernels: Vec::new(),
            scratch: Vec::new(),
            unavailable: false,
        }
    }

    /// Drop textures and kernels no recent frame used. Encoded frames keep
    /// their own references until the GPU is done with them.
    pub(crate) fn release_idle(&mut self) {
        if self.kernels.is_empty() && self.scratch.is_empty() {
            return;
        }
        let now = Instant::now();
        self.kernels
            .retain(|kernel| now.duration_since(kernel.used) < IDLE);
        self.scratch
            .retain(|scratch| now.duration_since(scratch.used) < IDLE);
    }

    /// Replace what is drawn inside `quad` with a gaussian blur of `sigma`
    /// device pixels of what is drawn there and around it. Must be called
    /// between render passes; the quad itself is drawn afterwards.
    pub(crate) fn blur(
        &mut self,
        device: &metal::DeviceRef,
        quad: &Quad,
        sigma: f32,
        target: &metal::TextureRef,
        viewport_size: Size<DevicePixels>,
        command_buffer: &metal::CommandBufferRef,
    ) {
        let viewport = [
            i32::from(viewport_size.width) as f32,
            i32::from(viewport_size.height) as f32,
        ];
        // Frosting stops where the quad is clipped, like the quad itself.
        let clip = quad.bounds.intersect(&quad.content_mask.bounds);
        if clip.size.width.0 <= 0. || clip.size.height.0 <= 0. || !(sigma > 0.) {
            return;
        }
        // The gaussian reaches about 3 sigma, so snapshot that much around the
        // glass: the blur near its edges then averages the backdrop beyond
        // them instead of fading.
        let bleed = (sigma * 3.).ceil() + 2.;
        let left = (clip.origin.x.0 - bleed).floor().max(0.);
        let top = (clip.origin.y.0 - bleed).floor().max(0.);
        let right = (clip.origin.x.0 + clip.size.width.0 + bleed)
            .ceil()
            .min(viewport[0]);
        let bottom = (clip.origin.y.0 + clip.size.height.0 + bleed)
            .ceil()
            .min(viewport[1]);
        if right - left < 1. || bottom - top < 1. {
            return;
        }
        let region = ((right - left) as u64, (bottom - top) as u64);
        let Some(kernel) = self.kernel(device, sigma) else {
            return;
        };
        let (original, blurred) = self.scratch(device, region, target.pixel_format());

        let blit = command_buffer.new_blit_command_encoder();
        blit.copy_from_texture(
            target,
            0,
            0,
            metal::MTLOrigin {
                x: left as u64,
                y: top as u64,
                z: 0,
            },
            metal::MTLSize {
                width: region.0,
                height: region.1,
                depth: 1,
            },
            &original,
            0,
            0,
            metal::MTLOrigin { x: 0, y: 0, z: 0 },
        );
        blit.end_encoding();
        // Safety: all three are live Metal objects held for this frame, and
        // the selector matches MPSUnaryImageKernel's encoding method.
        unsafe {
            let _: () = msg_send![
                *kernel,
                encodeToCommandBuffer: command_buffer.as_ptr() as *mut Object
                sourceTexture: original.as_ptr() as *mut Object
                destinationTexture: blurred.as_ptr() as *mut Object
            ];
        }

        let radii = quad.corner_radii;
        let params = BackdropCompositeParams {
            clip_origin: [clip.origin.x.0, clip.origin.y.0],
            clip_size: [clip.size.width.0, clip.size.height.0],
            bounds_origin: [quad.bounds.origin.x.0, quad.bounds.origin.y.0],
            bounds_size: [quad.bounds.size.width.0, quad.bounds.size.height.0],
            region_origin: [left, top],
            region_size: [region.0 as f32, region.1 as f32],
            viewport_size: viewport,
            corner_radii: [
                radii.top_left.0,
                radii.top_right.0,
                radii.bottom_right.0,
                radii.bottom_left.0,
            ],
        };
        let render_pass_descriptor = metal::RenderPassDescriptor::new();
        let color_attachment = render_pass_descriptor
            .color_attachments()
            .object_at(0)
            .unwrap();
        color_attachment.set_texture(Some(target));
        color_attachment.set_load_action(metal::MTLLoadAction::Load);
        color_attachment.set_store_action(metal::MTLStoreAction::Store);
        let encoder = command_buffer.new_render_command_encoder(render_pass_descriptor);
        encoder.set_viewport(metal::MTLViewport {
            originX: 0.0,
            originY: 0.0,
            width: viewport[0] as f64,
            height: viewport[1] as f64,
            znear: 0.0,
            zfar: 1.0,
        });
        encoder.set_render_pipeline_state(&self.pipeline_state);
        let params_ptr = &params as *const BackdropCompositeParams as *const c_void;
        let params_len = mem::size_of_val(&params) as u64;
        encoder.set_vertex_bytes(0, params_len, params_ptr);
        encoder.set_fragment_bytes(0, params_len, params_ptr);
        encoder.set_fragment_texture(0, Some(&blurred));
        encoder.set_fragment_texture(1, Some(&original));
        encoder.draw_primitives(metal::MTLPrimitiveType::Triangle, 0, 6);
        encoder.end_encoding();
    }

    /// The cached `MPSImageGaussianBlur` for `sigma` device pixels.
    fn kernel(&mut self, device: &metal::DeviceRef, sigma: f32) -> Option<StrongPtr> {
        let now = Instant::now();
        if let Some(cached) = self
            .kernels
            .iter_mut()
            .find(|cached| (cached.sigma - sigma).abs() < 0.01)
        {
            cached.used = now;
            return Some(cached.kernel.clone());
        }
        if self.unavailable {
            return None;
        }
        let Some(class) = Class::get("MPSImageGaussianBlur") else {
            log::error!("MPSImageGaussianBlur is unavailable; backdrop blur is off");
            self.unavailable = true;
            return None;
        };
        // Safety: alloc/init returns a +1 reference that StrongPtr takes over;
        // the device pointer is the renderer's live MTLDevice.
        let kernel = unsafe {
            let allocated: *mut Object = msg_send![class, alloc];
            let kernel: *mut Object = msg_send![
                allocated,
                initWithDevice: device.as_ptr() as *mut Object
                sigma: sigma
            ];
            if kernel.is_null() {
                log::error!("MPSImageGaussianBlur init failed; backdrop blur is off");
                self.unavailable = true;
                return None;
            }
            let kernel = StrongPtr::new(kernel);
            let _: () = msg_send![*kernel, setEdgeMode: MPS_EDGE_MODE_CLAMP];
            kernel
        };
        if self.kernels.len() >= MAX_CACHED {
            self.evict_kernel();
        }
        self.kernels.push(Kernel {
            sigma,
            kernel: kernel.clone(),
            used: now,
        });
        Some(kernel)
    }

    fn evict_kernel(&mut self) {
        if let Some(ix) = (0..self.kernels.len()).min_by_key(|&ix| self.kernels[ix].used) {
            self.kernels.remove(ix);
        }
    }

    /// The snapshot and blur textures for a region of `size`, reused while
    /// a frosted surface keeps its size.
    fn scratch(
        &mut self,
        device: &metal::DeviceRef,
        size: (u64, u64),
        format: metal::MTLPixelFormat,
    ) -> (metal::Texture, metal::Texture) {
        let now = Instant::now();
        if let Some(cached) = self.scratch.iter_mut().find(|cached| {
            cached.original.width() == size.0
                && cached.original.height() == size.1
                && cached.original.pixel_format() == format
        }) {
            cached.used = now;
            return (cached.original.clone(), cached.blurred.clone());
        }
        if self.scratch.len() >= MAX_CACHED {
            if let Some(ix) = (0..self.scratch.len()).min_by_key(|&ix| self.scratch[ix].used) {
                self.scratch.remove(ix);
            }
        }
        let new_texture = || {
            let descriptor = metal::TextureDescriptor::new();
            descriptor.set_width(size.0);
            descriptor.set_height(size.1);
            descriptor.set_pixel_format(format);
            descriptor
                .set_usage(metal::MTLTextureUsage::ShaderRead | metal::MTLTextureUsage::ShaderWrite);
            descriptor.set_storage_mode(metal::MTLStorageMode::Private);
            device.new_texture(&descriptor)
        };
        let scratch = Scratch {
            original: new_texture(),
            blurred: new_texture(),
            used: now,
        };
        let textures = (scratch.original.clone(), scratch.blurred.clone());
        self.scratch.push(scratch);
        textures
    }
}
