use std::ffi::{c_int, c_void};
use std::num::NonZeroU32;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use eframe::egui;
use eframe::glow::{self, HasContext};

use super::ffi;

struct UpdateCallbackData {
    egui_ctx: egui::Context,
}

unsafe extern "C" fn on_mpv_render_update(cb_ctx: *mut c_void) {
    if cb_ctx.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let data = &*(cb_ctx as *const UpdateCallbackData);
        data.egui_ctx.request_repaint();
    }));
}

/// Renders libmpv frames into an isolated offscreen OpenGL FBO and blits them into
/// egui's active framebuffer inside an `egui_glow::CallbackFn`.
pub struct GlVideoRenderer {
    mpv_handle: *mut ffi::mpv_handle,
    render_ctx: *mut ffi::mpv_render_context,
    callback_data: Option<Box<UpdateCallbackData>>,
    force_redraw: Arc<AtomicBool>,
    has_rendered_frame: bool,
    fbo: Option<glow::Framebuffer>,
    fbo_gl_id: c_int,
    texture: Option<glow::Texture>,
    width: i32,
    height: i32,
    max_texture_size: i32,
    init_error: Option<String>,
    debug_gl: bool,
}

// Accessed only via Arc<Mutex<GlVideoRenderer>> on the GL thread.
unsafe impl Send for GlVideoRenderer {}

impl GlVideoRenderer {
    pub fn new(mpv_handle: *mut ffi::mpv_handle) -> Self {
        Self {
            mpv_handle,
            render_ctx: ptr::null_mut(),
            callback_data: None,
            force_redraw: Arc::new(AtomicBool::new(true)),
            has_rendered_frame: false,
            fbo: None,
            fbo_gl_id: 0,
            texture: None,
            width: 0,
            height: 0,
            max_texture_size: 4096,
            init_error: None,
            debug_gl: std::env::var_os("AEONFLUX_DEBUG_GL").is_some()
                || std::env::var_os("FLUX_DEBUG_GL").is_some(),
        }
    }

    /// Force a re-render into the offscreen FBO on the next paint (e.g., on file load or video reconfig).
    pub fn mark_dirty(&self) {
        self.force_redraw.store(true, Ordering::Release);
    }

    pub fn init_error(&self) -> Option<&str> {
        self.init_error.as_deref()
    }

    /// Reset OpenGL pipeline state to the standard defaults required by libmpv's OpenGL render API.
    unsafe fn reset_gl_for_mpv(gl: &glow::Context) {
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.bind_vertex_array(None);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);
        gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
        gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
        gl.use_program(None);
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, None);
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::BLEND);
        gl.disable(glow::DEPTH_TEST);
        gl.disable(glow::CULL_FACE);
        gl.disable(glow::FRAMEBUFFER_SRGB);
        gl.color_mask(true, true, true, true);
    }

    /// Reset pixel-transfer state that mpv may leave modified after uploading video planes.
    unsafe fn cleanup_gl_after_mpv(gl: &glow::Context) {
        gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
        gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, 0);
        gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, 0);
        gl.disable(glow::FRAMEBUFFER_SRGB);
        gl.color_mask(true, true, true, true);
    }

    fn ensure_initialized(&mut self, gl: &glow::Context, egui_ctx: &egui::Context) -> bool {
        if !self.render_ctx.is_null() {
            return true;
        }
        if self.init_error.is_some() || self.mpv_handle.is_null() {
            return false;
        }

        unsafe {
            let max_tex = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
            if max_tex >= 512 {
                self.max_texture_size = max_tex;
            }
            Self::reset_gl_for_mpv(gl);
        }

        let mut gl_init = ffi::mpv_opengl_init_params {
            get_proc_address: Some(ffi::gl_get_proc_address),
            get_proc_address_ctx: ptr::null_mut(),
        };

        let mut params = [
            ffi::mpv_render_param {
                param_type: ffi::MPV_RENDER_PARAM_API_TYPE,
                data: ffi::MPV_RENDER_API_TYPE_OPENGL.as_ptr() as *mut c_void,
            },
            ffi::mpv_render_param {
                param_type: ffi::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: &mut gl_init as *mut ffi::mpv_opengl_init_params as *mut c_void,
            },
            ffi::mpv_render_param {
                param_type: ffi::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];

        let mut ctx_ptr: *mut ffi::mpv_render_context = ptr::null_mut();
        let rc = unsafe {
            ffi::mpv_render_context_create(&mut ctx_ptr, self.mpv_handle, params.as_mut_ptr())
        };

        if rc < 0 || ctx_ptr.is_null() {
            self.init_error = Some(format!(
                "Failed to initialize libmpv OpenGL renderer: {}",
                ffi::error_string(rc)
            ));
            return false;
        }

        let cb_box = Box::new(UpdateCallbackData {
            egui_ctx: egui_ctx.clone(),
        });
        let cb_raw = (&*cb_box) as *const UpdateCallbackData as *mut c_void;

        unsafe {
            ffi::mpv_render_context_set_update_callback(
                ctx_ptr,
                Some(on_mpv_render_update),
                cb_raw,
            );
            Self::cleanup_gl_after_mpv(gl);
        }

        self.render_ctx = ctx_ptr;
        self.callback_data = Some(cb_box);
        self.force_redraw.store(true, Ordering::Release);
        self.has_rendered_frame = false;
        true
    }

    fn ensure_fbo(&mut self, gl: &glow::Context, width: i32, height: i32) -> bool {
        let w = width.clamp(1, self.max_texture_size);
        let h = height.clamp(1, self.max_texture_size);
        if self.fbo.is_some() && self.width == w && self.height == h {
            return false;
        }

        unsafe {
            if let Some(old_fbo) = self.fbo.take() {
                gl.delete_framebuffer(old_fbo);
            }
            if let Some(old_tex) = self.texture.take() {
                gl.delete_texture(old_tex);
            }

            let tex = match gl.create_texture() {
                Ok(t) => t,
                Err(_) => return false,
            };
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w,
                h,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);

            let fbo = match gl.create_framebuffer() {
                Ok(f) => f,
                Err(_) => {
                    gl.delete_texture(tex);
                    return false;
                }
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );

            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                if self.debug_gl {
                    eprintln!("[AeonFlux GL] Incomplete FBO ({w}x{h}): status=0x{status:x}");
                }
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                gl.delete_framebuffer(fbo);
                gl.delete_texture(tex);
                return false;
            }

            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0.047, 0.051, 0.067, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);

            let fbo_id = gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING);
            self.fbo = Some(fbo);
            self.fbo_gl_id = fbo_id;
            self.texture = Some(tex);
            self.width = w;
            self.height = h;
            self.has_rendered_frame = false;
        }
        true
    }

    /// Paint the current video frame into the viewport described by `info`.
    pub fn paint(
        &mut self,
        gl: &glow::Context,
        info: &egui::PaintCallbackInfo,
        egui_ctx: &egui::Context,
        intermediate_fbo: Option<glow::Framebuffer>,
    ) {
        let vp = info.viewport_in_pixels();
        let clip = info.clip_rect_in_pixels();
        if vp.width_px <= 0 || vp.height_px <= 0 || clip.width_px <= 0 || clip.height_px <= 0 {
            return;
        }

        // Save OpenGL state managed by egui_glow.
        let (
            prev_draw_fbo,
            prev_read_fbo,
            prev_viewport,
            prev_scissor_box,
            prev_scissor_enabled,
            prev_blend_enabled,
            prev_srgb_enabled,
            prev_active_tex,
            prev_program,
            prev_vao,
        ) = unsafe {
            let draw_fbo = gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING);
            let read_fbo = gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING);
            let mut viewport = [0i32; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            let mut scissor_box = [0i32; 4];
            gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor_box);
            let scissor = gl.is_enabled(glow::SCISSOR_TEST);
            let blend = gl.is_enabled(glow::BLEND);
            let srgb = gl.is_enabled(glow::FRAMEBUFFER_SRGB);
            let active_tex = gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32;
            let program = gl.get_parameter_i32(glow::CURRENT_PROGRAM) as u32;
            let vao = gl.get_parameter_i32(glow::VERTEX_ARRAY_BINDING) as u32;
            (
                draw_fbo,
                read_fbo,
                viewport,
                scissor_box,
                scissor,
                blend,
                srgb,
                active_tex,
                program,
                vao,
            )
        };

        let initialized = self.ensure_initialized(gl, egui_ctx);
        let resized = self.ensure_fbo(gl, vp.width_px, vp.height_px);

        if initialized && self.fbo.is_some() {
            // Drain mpv's update flag on the render thread.
            let update_flags = unsafe { ffi::mpv_render_context_update(self.render_ctx) };
            let mpv_has_frame = (update_flags & ffi::MPV_RENDER_UPDATE_FRAME) != 0;
            let force = self.force_redraw.swap(false, Ordering::AcqRel);

            if mpv_has_frame || force || resized || !self.has_rendered_frame {
                unsafe {
                    Self::reset_gl_for_mpv(gl);
                }

                let mut fbo_param = ffi::mpv_opengl_fbo {
                    fbo: self.fbo_gl_id,
                    w: self.width,
                    h: self.height,
                    internal_format: glow::RGBA8 as c_int,
                };
                let mut flip_y: c_int = 1;
                let mut depth: c_int = 8;
                let mut block_for_target_time: c_int = 0;

                let mut params = [
                    ffi::mpv_render_param {
                        param_type: ffi::MPV_RENDER_PARAM_OPENGL_FBO,
                        data: &mut fbo_param as *mut ffi::mpv_opengl_fbo as *mut c_void,
                    },
                    ffi::mpv_render_param {
                        param_type: ffi::MPV_RENDER_PARAM_FLIP_Y,
                        data: &mut flip_y as *mut c_int as *mut c_void,
                    },
                    ffi::mpv_render_param {
                        param_type: ffi::MPV_RENDER_PARAM_DEPTH,
                        data: &mut depth as *mut c_int as *mut c_void,
                    },
                    ffi::mpv_render_param {
                        param_type: ffi::MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                        data: &mut block_for_target_time as *mut c_int as *mut c_void,
                    },
                    ffi::mpv_render_param {
                        param_type: ffi::MPV_RENDER_PARAM_INVALID,
                        data: ptr::null_mut(),
                    },
                ];

                let rc = unsafe {
                    ffi::mpv_render_context_render(self.render_ctx, params.as_mut_ptr())
                };
                if rc >= 0 {
                    self.has_rendered_frame = true;
                } else if self.debug_gl {
                    eprintln!("[AeonFlux mpv] render failed: {}", ffi::error_string(rc));
                }

                unsafe {
                    Self::cleanup_gl_after_mpv(gl);
                }
            }
        }

        // Blit our offscreen FBO into egui's target framebuffer using the exact egui clip rect.
        let prev_draw_fbo_handle = u32::try_from(prev_draw_fbo)
            .ok()
            .and_then(NonZeroU32::new)
            .map(glow::NativeFramebuffer);
        let prev_read_fbo_handle = u32::try_from(prev_read_fbo)
            .ok()
            .and_then(NonZeroU32::new)
            .map(glow::NativeFramebuffer);
        let target_fbo = intermediate_fbo.or(prev_draw_fbo_handle);

        unsafe {
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, target_fbo);
            gl.disable(glow::FRAMEBUFFER_SRGB);
            gl.disable(glow::BLEND);
            gl.color_mask(true, true, true, true);

            // CRITICAL: mpv overwrites glScissor during render(), so always set the exact
            // clip rect before blitting to prevent flickering / clipped bands!
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(clip.left_px, clip.from_bottom_px, clip.width_px, clip.height_px);

            if let Some(src_fbo) = self.fbo {
                let blit_filter = if self.width == vp.width_px && self.height == vp.height_px {
                    glow::NEAREST
                } else {
                    glow::LINEAR
                };

                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(src_fbo));
                gl.blit_framebuffer(
                    0,
                    0,
                    self.width,
                    self.height,
                    vp.left_px,
                    vp.from_bottom_px,
                    vp.left_px + vp.width_px,
                    vp.from_bottom_px + vp.height_px,
                    glow::COLOR_BUFFER_BIT,
                    blit_filter,
                );
            }

            if self.debug_gl {
                let err = gl.get_error();
                if err != glow::NO_ERROR {
                    eprintln!("[AeonFlux GL] error after video blit: 0x{err:x}");
                }
            }

            // Restore all saved OpenGL state cleanly for egui_glow.
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, prev_draw_fbo_handle);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, prev_read_fbo_handle);
            gl.viewport(
                prev_viewport[0],
                prev_viewport[1],
                prev_viewport[2],
                prev_viewport[3],
            );
            gl.scissor(
                prev_scissor_box[0],
                prev_scissor_box[1],
                prev_scissor_box[2],
                prev_scissor_box[3],
            );
            if prev_scissor_enabled {
                gl.enable(glow::SCISSOR_TEST);
            } else {
                gl.disable(glow::SCISSOR_TEST);
            }
            if prev_blend_enabled {
                gl.enable(glow::BLEND);
            } else {
                gl.disable(glow::BLEND);
            }
            if prev_srgb_enabled {
                gl.enable(glow::FRAMEBUFFER_SRGB);
            } else {
                gl.disable(glow::FRAMEBUFFER_SRGB);
            }
            gl.active_texture(prev_active_tex);
            gl.use_program(NonZeroU32::new(prev_program).map(glow::NativeProgram));
            gl.bind_vertex_array(NonZeroU32::new(prev_vao).map(glow::NativeVertexArray));
        }
    }

    /// Must be called on the OpenGL thread BEFORE `MpvPlayer::destroy()`.
    pub fn destroy(&mut self, gl: Option<&glow::Context>) {
        if !self.render_ctx.is_null() {
            unsafe {
                ffi::mpv_render_context_set_update_callback(self.render_ctx, None, ptr::null_mut());
                ffi::mpv_render_context_free(self.render_ctx);
            }
            self.render_ctx = ptr::null_mut();
        }
        self.callback_data = None;
        self.mpv_handle = ptr::null_mut();
        self.has_rendered_frame = false;

        if let Some(gl) = gl {
            unsafe {
                if let Some(fbo) = self.fbo.take() {
                    gl.delete_framebuffer(fbo);
                }
                if let Some(tex) = self.texture.take() {
                    gl.delete_texture(tex);
                }
            }
        }
    }
}

impl Drop for GlVideoRenderer {
    fn drop(&mut self) {
        // Always detach and free mpv's render context before `callback_data` is dropped
        // so libmpv's background thread can never invoke `on_mpv_render_update` on freed memory.
        self.destroy(None);
    }
}
