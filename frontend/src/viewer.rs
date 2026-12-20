//! WebGL2 viewport. Float pixels (HU for CT) live in an R32F texture; window/level/invert happen in the shader,
//! so W/L dragging is a uniform change and costs nothing on the CPU. Measurements draw on a 2D overlay canvas.

use js_sys::{Float32Array, Object, Reflect};
use std::f64::consts::PI;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use web_sys::{CanvasRenderingContext2d as Ctx2d, HtmlCanvasElement, WebGl2RenderingContext as GL, WebGlBuffer, WebGlTexture, WebGlUniformLocation};

const VS: &str = "#version 300 es
in vec2 aPos; in vec2 aUv; out vec2 vUv;
void main() { vUv = aUv; gl_Position = vec4(aPos, 0.0, 1.0); }";

const FS: &str = "#version 300 es
precision highp float;
uniform sampler2D uTex; uniform float uLo; uniform float uSpan; uniform bool uInvert;
in vec2 vUv; out vec4 color;
void main() {
  float v = clamp((texture(uTex, vUv).r - uLo) / uSpan, 0.0, 1.0); // DICOM PS3.3 C.11.2.1.2 linear window
  if (uInvert) v = 1.0 - v;
  color = vec4(vec3(v), 1.0);
}";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum AnnKind {
    Length,
    Roi,
    /// x0,y0 → vertex x1,y1 → x2,y2
    Angle,
    /// tail x0,y0 → head x1,y1
    Arrow,
    /// label at x0,y0
    Text,
    /// double-clicked lesion: outline `pts`, long axis x0,y0 → x1,y1, label `text`
    Lesion,
}

/// A measurement or note in image pixel coordinates.
#[derive(Clone, Debug, Default)]
pub struct Ann {
    pub kind: AnnKind,
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub text: String,
    /// outline pixels (Lesion only)
    pub pts: Vec<[u16; 2]>,
}

impl Default for AnnKind {
    fn default() -> Self {
        AnnKind::Length
    }
}

impl Ann {
    pub fn new(kind: AnnKind, x: f64, y: f64) -> Self {
        Ann { kind, x0: x, y0: y, x1: x, y1: y, x2: x, y2: y, text: String::new(), pts: vec![] }
    }
}

#[derive(Clone)]
pub struct Img {
    pub data: Rc<Vec<f32>>,
    pub w: usize,
    pub h: usize,
    pub sx: f64,
    pub sy: f64,
}

pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub struct Viewer {
    canvas: HtmlCanvasElement,
    overlay: HtmlCanvasElement,
    gl: GL,
    ctx: Ctx2d,
    linear: bool,
    u_lo: Option<WebGlUniformLocation>,
    u_span: Option<WebGlUniformLocation>,
    u_invert: Option<WebGlUniformLocation>,
    buf: WebGlBuffer,
    tex: WebGlTexture,
    pub image: Option<Img>,
    pub center: f64,
    pub width: f64,
    pub invert: bool,
    /// LINEAR_EXACT window for float data
    pub exact: bool,
    /// false → measurements in px
    pub calibrated: bool,
    pub zoom: f64,
    pub pan_x: f64,
    pub pan_y: f64,
    pub smooth: bool,
    pub annotations: Vec<Ann>,
    pub draft: Option<Ann>,
    /// angle tool: 1 while dragging the first arm, 2 while placing the second
    pub draft_stage: u8,
    /// reference lines (image coords): vertical at .0, horizontal at .1
    pub crosshair: Option<(f64, f64)>,
    /// magnifier centre (CSS px)
    pub lens: Option<(f64, f64)>,
    css_w: f64,
    css_h: f64,
}

/// JS `toPrecision(3)` for the small-range values (SUV, ADC) where rounding would hide everything.
pub fn prec3(v: f64) -> String {
    if v == 0.0 || !v.is_finite() {
        return format!("{v:.2}");
    }
    let mag = v.abs().log10().floor() as i32;
    format!("{v:.*}", (2 - mag).max(0) as usize)
}

impl Viewer {
    pub fn new(canvas: HtmlCanvasElement, overlay: HtmlCanvasElement) -> Result<Self, String> {
        let opts = Object::new();
        let _ = Reflect::set(&opts, &"antialias".into(), &false.into());
        let _ = Reflect::set(&opts, &"alpha".into(), &false.into());
        let gl: GL = canvas
            .get_context_with_context_options("webgl2", &opts)
            .ok()
            .flatten()
            .and_then(|c| c.dyn_into().ok())
            .ok_or("WebGL2 is not available")?;
        let ctx: Ctx2d = overlay.get_context("2d").ok().flatten().and_then(|c| c.dyn_into().ok()).ok_or("2D canvas is not available")?;
        let linear = gl.get_extension("OES_texture_float_linear").ok().flatten().is_some();
        let prog = gl.create_program().ok_or("WebGL: no program")?;
        for (ty, src) in [(GL::VERTEX_SHADER, VS), (GL::FRAGMENT_SHADER, FS)] {
            let s = gl.create_shader(ty).ok_or("WebGL: no shader")?;
            gl.shader_source(&s, src);
            gl.compile_shader(&s);
            if !gl.get_shader_parameter(&s, GL::COMPILE_STATUS).as_bool().unwrap_or(false) {
                return Err(gl.get_shader_info_log(&s).unwrap_or_default());
            }
            gl.attach_shader(&prog, &s);
        }
        gl.link_program(&prog);
        gl.use_program(Some(&prog));
        let buf = gl.create_buffer().ok_or("WebGL: no buffer")?;
        gl.bind_buffer(GL::ARRAY_BUFFER, Some(&buf));
        for (name, offset) in [("aPos", 0), ("aUv", 8)] {
            let a = gl.get_attrib_location(&prog, name) as u32;
            gl.enable_vertex_attrib_array(a);
            gl.vertex_attrib_pointer_with_i32(a, 2, GL::FLOAT, false, 16, offset);
        }
        let tex = gl.create_texture().ok_or("WebGL: no texture")?;
        gl.bind_texture(GL::TEXTURE_2D, Some(&tex));
        gl.pixel_storei(GL::UNPACK_ALIGNMENT, 1);
        for p in [GL::TEXTURE_WRAP_S, GL::TEXTURE_WRAP_T] {
            gl.tex_parameteri(GL::TEXTURE_2D, p, GL::CLAMP_TO_EDGE as i32);
        }
        let mut v = Viewer {
            u_lo: gl.get_uniform_location(&prog, "uLo"),
            u_span: gl.get_uniform_location(&prog, "uSpan"),
            u_invert: gl.get_uniform_location(&prog, "uInvert"),
            canvas, overlay, gl, ctx, linear, buf, tex,
            image: None, center: 40.0, width: 400.0, invert: false, exact: false, calibrated: true,
            zoom: 1.0, pan_x: 0.0, pan_y: 0.0, smooth: true, annotations: vec![], draft: None, draft_stage: 0, crosshair: None, lens: None,
            css_w: 1.0, css_h: 1.0,
        };
        v.set_smooth(true);
        Ok(v)
    }

    pub fn set_smooth(&mut self, on: bool) {
        let f = if on && self.linear { GL::LINEAR } else { GL::NEAREST } as i32;
        self.gl.bind_texture(GL::TEXTURE_2D, Some(&self.tex));
        self.gl.tex_parameteri(GL::TEXTURE_2D, GL::TEXTURE_MIN_FILTER, f);
        self.gl.tex_parameteri(GL::TEXTURE_2D, GL::TEXTURE_MAG_FILTER, f);
        self.smooth = on;
    }

    /// Match both canvases to the viewport's size at device resolution.
    pub fn resize(&mut self) {
        let Some(parent) = self.canvas.parent_element() else { return };
        let r = parent.get_bounding_client_rect();
        let dpr = web_sys::window().map(|w| w.device_pixel_ratio()).unwrap_or(1.0);
        for c in [&self.canvas, &self.overlay] {
            c.set_width((r.width() * dpr).round() as u32);
            c.set_height((r.height() * dpr).round() as u32);
            let _ = c.style().set_property("width", &format!("{}px", r.width()));
            let _ = c.style().set_property("height", &format!("{}px", r.height()));
        }
        self.css_w = r.width().max(1.0);
        self.css_h = r.height().max(1.0);
    }

    pub fn set_image(&mut self, img: Img) {
        let gl = &self.gl;
        let same = self.image.as_ref().is_some_and(|o| o.w == img.w && o.h == img.h);
        gl.bind_texture(GL::TEXTURE_2D, Some(&self.tex));
        // SAFETY: the view is consumed by the upload before anything can allocate in wasm memory.
        let view = unsafe { Float32Array::view(&img.data) };
        let (w, h) = (img.w as i32, img.h as i32);
        let _ = if same {
            gl.tex_sub_image_2d_with_i32_and_i32_and_u32_and_type_and_opt_array_buffer_view(GL::TEXTURE_2D, 0, 0, 0, w, h, GL::RED, GL::FLOAT, Some(&view))
        } else {
            gl.tex_image_2d_with_i32_and_i32_and_i32_and_format_and_type_and_opt_array_buffer_view(GL::TEXTURE_2D, 0, GL::R32F as i32, w, h, 0, GL::RED, GL::FLOAT, Some(&view))
        };
        self.image = Some(img);
    }

    pub fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    /// Image rect on screen in CSS px, honouring physical pixel spacing.
    pub fn rect(&self) -> Rect {
        let Some(i) = &self.image else { return Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 } };
        let (pw, ph) = (i.w as f64 * i.sx, i.h as f64 * i.sy);
        let s = (self.css_w / pw).min(self.css_h / ph) * self.zoom;
        let (dw, dh) = (pw * s, ph * s);
        Rect { x: (self.css_w - dw) / 2.0 + self.pan_x, y: (self.css_h - dh) / 2.0 + self.pan_y, w: dw, h: dh }
    }

    pub fn to_image(&self, cx: f64, cy: f64) -> (f64, f64) {
        let (r, (w, h)) = (self.rect(), self.image.as_ref().map_or((1, 1), |i| (i.w, i.h)));
        ((cx - r.x) / r.w * w as f64, (cy - r.y) / r.h * h as f64)
    }

    fn to_screen(&self, ix: f64, iy: f64) -> (f64, f64) {
        let (r, (w, h)) = (self.rect(), self.image.as_ref().map_or((1, 1), |i| (i.w, i.h)));
        (r.x + ix / w as f64 * r.w, r.y + iy / h as f64 * r.h)
    }

    pub fn value_at(&self, ix: f64, iy: f64) -> Option<f32> {
        let i = self.image.as_ref()?;
        let (x, y) = (ix.floor(), iy.floor());
        (x >= 0.0 && y >= 0.0 && (x as usize) < i.w && (y as usize) < i.h).then(|| i.data[y as usize * i.w + x as usize])
    }

    /// Zoom keeping the point under the cursor fixed.
    pub fn zoom_at(&mut self, factor: f64, cx: f64, cy: f64) {
        let z = (self.zoom * factor).clamp(0.1, 40.0);
        let f = z / self.zoom;
        self.pan_x = cx - self.css_w / 2.0 - (cx - self.css_w / 2.0 - self.pan_x) * f;
        self.pan_y = cy - self.css_h / 2.0 - (cy - self.css_h / 2.0 - self.pan_y) * f;
        self.zoom = z;
    }

    pub fn render(&self) {
        let gl = &self.gl;
        gl.viewport(0, 0, self.canvas.width() as i32, self.canvas.height() as i32);
        gl.clear_color(0.0, 0.0, 0.0, 1.0);
        gl.clear(GL::COLOR_BUFFER_BIT);
        let _ = self.ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        self.ctx.clear_rect(0.0, 0.0, self.overlay.width() as f64, self.overlay.height() as f64);
        if self.image.is_none() {
            return;
        }
        let r = self.rect();
        let x = |v: f64| (v / self.css_w * 2.0 - 1.0) as f32;
        let y = |v: f64| (1.0 - v / self.css_h * 2.0) as f32;
        let (x0, x1, y0, y1) = (x(r.x), x(r.x + r.w), y(r.y), y(r.y + r.h));
        let verts = [x0, y0, 0.0, 0.0, x1, y0, 1.0, 0.0, x0, y1, 0.0, 1.0, x1, y1, 1.0, 1.0];
        gl.bind_buffer(GL::ARRAY_BUFFER, Some(&self.buf));
        gl.buffer_data_with_array_buffer_view(GL::ARRAY_BUFFER, &Float32Array::from(&verts[..]), GL::DYNAMIC_DRAW);
        let (lo, span) = if self.exact {
            (self.center - self.width / 2.0, self.width.max(1e-12))
        } else {
            (self.center - 0.5 - (self.width - 1.0) / 2.0, (self.width - 1.0).max(1.0))
        };
        gl.uniform1f(self.u_lo.as_ref(), lo as f32);
        gl.uniform1f(self.u_span.as_ref(), span as f32);
        gl.uniform1i(self.u_invert.as_ref(), self.invert as i32);
        gl.draw_arrays(GL::TRIANGLE_STRIP, 0, 4);
        self.draw_annotations();
        self.draw_crosshair();
        self.draw_lens();
    }

    /// Image + measurements + scale bar, without the DOM text overlays (so no patient details), at device resolution.
    pub fn snapshot(&mut self) -> Option<HtmlCanvasElement> {
        self.image.as_ref()?;
        let (cross, lens) = (self.crosshair.take(), self.lens.take());
        self.render();
        let out: HtmlCanvasElement = web_sys::window()?.document()?.create_element("canvas").ok()?.dyn_into().ok()?;
        out.set_width(self.canvas.width());
        out.set_height(self.canvas.height());
        let ctx: Ctx2d = out.get_context("2d").ok()??.dyn_into().ok()?;
        // WebGL's buffer is still valid in the same task as the draw call.
        let _ = ctx.draw_image_with_html_canvas_element(&self.canvas, 0.0, 0.0);
        let _ = ctx.draw_image_with_html_canvas_element(&self.overlay, 0.0, 0.0);
        // every exported image carries the notice
        let dpr = web_sys::window().map(|w| w.device_pixel_ratio()).unwrap_or(1.0);
        ctx.set_font(&format!("{}px -apple-system, system-ui, sans-serif", (11.0 * dpr).round()));
        ctx.set_fill_style_str("rgba(255,255,255,.75)");
        let _ = ctx.fill_text("DICOM Viewer · Not for diagnostic use", 8.0 * dpr, out.height() as f64 - 8.0 * dpr);
        (self.crosshair, self.lens) = (cross, lens);
        self.render();
        Some(out)
    }

    fn draw_crosshair(&self) {
        let Some((cx, cy)) = self.crosshair else { return };
        let (r, ctx) = (self.rect(), &self.ctx);
        let (sx, sy) = self.to_screen(cx + 0.5, cy + 0.5);
        ctx.set_stroke_style_str("rgba(90,169,255,.75)");
        ctx.set_line_width(1.0);
        ctx.begin_path();
        ctx.move_to(sx, r.y);
        ctx.line_to(sx, r.y + r.h);
        ctx.move_to(r.x, sy);
        ctx.line_to(r.x + r.w, sy);
        ctx.stroke();
    }

    /// 3× magnifier: a circle of the rendered image around the pointer.
    fn draw_lens(&self) {
        let Some((x, y)) = self.lens else { return };
        let dpr = web_sys::window().map(|w| w.device_pixel_ratio()).unwrap_or(1.0);
        let (rad, z, ctx) = (80.0, 3.0, &self.ctx);
        let src = rad / z;
        ctx.save();
        ctx.begin_path();
        let _ = ctx.arc(x, y, rad, 0.0, PI * 2.0);
        ctx.clip();
        let _ = ctx.draw_image_with_html_canvas_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
            &self.canvas, (x - src) * dpr, (y - src) * dpr, src * 2.0 * dpr, src * 2.0 * dpr, x - rad, y - rad, rad * 2.0, rad * 2.0,
        );
        ctx.restore();
        ctx.set_stroke_style_str("#5aa9ff");
        ctx.set_line_width(2.0);
        ctx.begin_path();
        let _ = ctx.arc(x, y, rad, 0.0, PI * 2.0);
        ctx.stroke();
    }

    fn draw_annotations(&self) {
        let ctx = &self.ctx;
        let dpr = web_sys::window().map(|w| w.device_pixel_ratio()).unwrap_or(1.0);
        let _ = ctx.set_transform(dpr, 0.0, 0.0, dpr, 0.0, 0.0);
        ctx.set_line_width(1.5);
        ctx.set_font("12px -apple-system, system-ui, sans-serif");
        self.draw_scale_bar();
        for (a, draft) in self.annotations.iter().map(|a| (a, false)).chain(self.draft.iter().map(|a| (a, true))) {
            let color = if draft { "#ffd54a" } else { "#4ade80" };
            let (p, q, r) = (self.to_screen(a.x0, a.y0), self.to_screen(a.x1, a.y1), self.to_screen(a.x2, a.y2));
            ctx.set_stroke_style_str(color);
            ctx.set_fill_style_str(color);
            ctx.begin_path();
            let (lx, ly) = match a.kind {
                AnnKind::Length => {
                    ctx.move_to(p.0, p.1);
                    ctx.line_to(q.0, q.1);
                    ctx.stroke();
                    for e in [p, q] {
                        ctx.fill_rect(e.0 - 2.0, e.1 - 2.0, 4.0, 4.0);
                    }
                    (p.0.max(q.0) + 6.0, p.1.min(q.1))
                }
                AnnKind::Roi => {
                    let _ = ctx.ellipse((p.0 + q.0) / 2.0, (p.1 + q.1) / 2.0, (q.0 - p.0).abs() / 2.0, (q.1 - p.1).abs() / 2.0, 0.0, 0.0, PI * 2.0);
                    ctx.stroke();
                    (p.0.max(q.0) + 6.0, p.1.min(q.1))
                }
                AnnKind::Angle => {
                    ctx.move_to(p.0, p.1);
                    ctx.line_to(q.0, q.1);
                    if draft && self.draft_stage < 2 {
                        ctx.stroke();
                        continue;
                    }
                    ctx.line_to(r.0, r.1);
                    ctx.stroke();
                    (q.0 + 8.0, q.1 - 6.0)
                }
                AnnKind::Arrow => {
                    ctx.move_to(p.0, p.1);
                    ctx.line_to(q.0, q.1);
                    let ang = (q.1 - p.1).atan2(q.0 - p.0);
                    for s in [-0.45f64, 0.45] {
                        ctx.move_to(q.0, q.1);
                        ctx.line_to(q.0 - 12.0 * (ang + s).cos(), q.1 - 12.0 * (ang + s).sin());
                    }
                    ctx.stroke();
                    continue;
                }
                AnnKind::Lesion => {
                    // one screen-sized dot per outline pixel reads as a contour at any zoom
                    let (o, u) = (self.to_screen(0.0, 0.0), self.to_screen(1.0, 1.0));
                    let (pw, ph) = ((u.0 - o.0).max(1.5), (u.1 - o.1).max(1.5));
                    ctx.set_fill_style_str("#ff7ab6");
                    for e in &a.pts {
                        let s = self.to_screen(e[0] as f64, e[1] as f64);
                        ctx.fill_rect(s.0, s.1, pw, ph);
                    }
                    ctx.set_fill_style_str(color);
                    ctx.move_to(p.0, p.1);
                    ctx.line_to(q.0, q.1);
                    ctx.stroke();
                    (p.0.max(q.0) + 8.0, p.1.min(q.1) - 4.0)
                }
                AnnKind::Text => {
                    ctx.set_font("bold 13px -apple-system, system-ui, sans-serif");
                    (p.0, p.1)
                }
            };
            for (i, t) in self.measure(a).split('\n').filter(|t| !t.is_empty()).enumerate() {
                let w = ctx.measure_text(t).map(|m| m.width()).unwrap_or(0.0);
                ctx.set_fill_style_str("rgba(0,0,0,.6)");
                ctx.fill_rect(lx - 2.0, ly + i as f64 * 15.0 - 11.0, w + 4.0, 14.0);
                ctx.set_fill_style_str(color);
                let _ = ctx.fill_text(t, lx, ly + i as f64 * 15.0);
            }
            ctx.set_font("12px -apple-system, system-ui, sans-serif");
        }
    }

    /// Calibrated scale bar (1/2/5 × 10ⁿ mm) along the bottom edge.
    fn draw_scale_bar(&self) {
        let (Some(i), true) = (&self.image, self.calibrated) else { return };
        let ctx = &self.ctx;
        let px_per_mm = self.rect().w / (i.w as f64 * i.sx);
        let target = 120.0 / px_per_mm;
        let mm = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0].into_iter().find(|v| *v >= target / 2.0).unwrap_or(500.0);
        let (len, y) = (mm * px_per_mm, self.css_h - 88.0); // above the HUD hotbar and the bottom orientation label
        let x = self.css_w / 2.0 - len / 2.0;
        ctx.set_stroke_style_str("#e8e8e8");
        ctx.set_fill_style_str("#e8e8e8");
        ctx.begin_path();
        ctx.move_to(x, y - 4.0);
        ctx.line_to(x, y);
        ctx.line_to(x + len, y);
        ctx.line_to(x + len, y - 4.0);
        ctx.stroke();
        ctx.set_text_align("center");
        let label = if mm >= 10.0 { format!("{} cm", mm / 10.0) } else { format!("{mm} mm") };
        let _ = ctx.fill_text(&label, self.css_w / 2.0, y - 6.0);
        ctx.set_text_align("left");
    }

    /// Length in mm (px if uncalibrated), or ellipse ROI stats on the current slice.
    fn measure(&self, a: &Ann) -> String {
        self.image.as_ref().map_or(String::new(), |img| measure(img, self.calibrated, a))
    }
}

/// Text shown beside an annotation: length, angle, ROI stats or the note itself. Also used for CSV export.
pub fn measure(img: &Img, calibrated: bool, a: &Ann) -> String {
    {
        let (sx, sy) = (img.sx, img.sy);
        let unit = if calibrated { "mm" } else { "px" };
        match a.kind {
            AnnKind::Length => return format!("{:.1} {unit}", ((a.x1 - a.x0) * sx).hypot((a.y1 - a.y0) * sy)),
            AnnKind::Angle => {
                let (ux, uy, vx, vy) = ((a.x0 - a.x1) * sx, (a.y0 - a.y1) * sy, (a.x2 - a.x1) * sx, (a.y2 - a.y1) * sy);
                let d = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
                return if d == 0.0 { String::new() } else { format!("{:.1}°", ((ux * vx + uy * vy) / d).clamp(-1.0, 1.0).acos().to_degrees()) };
            }
            AnnKind::Arrow => return String::new(),
            AnnKind::Text | AnnKind::Lesion => return a.text.clone(),
            AnnKind::Roi => {}
        }
        let (cx, cy) = ((a.x0 + a.x1) / 2.0, (a.y0 + a.y1) / 2.0);
        let (rx, ry) = ((a.x1 - a.x0).abs() / 2.0, (a.y1 - a.y0).abs() / 2.0);
        if rx < 0.5 || ry < 0.5 {
            return String::new();
        }
        let (mut n, mut sum, mut sq, mut min, mut max) = (0.0, 0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY);
        let ys = (cy - ry).floor().max(0.0) as usize..=((cy + ry).ceil() as usize).min(img.h - 1);
        for y in ys {
            for x in (cx - rx).floor().max(0.0) as usize..=((cx + rx).ceil() as usize).min(img.w - 1) {
                let (dx, dy) = ((x as f64 + 0.5 - cx) / rx, (y as f64 + 0.5 - cy) / ry);
                if dx * dx + dy * dy > 1.0 {
                    continue;
                }
                let v = img.data[y * img.w + x] as f64;
                n += 1.0;
                sum += v;
                sq += v * v;
                min = min.min(v);
                max = max.max(v);
            }
        }
        if n == 0.0 {
            return String::new();
        }
        let mean = sum / n;
        let sd = (sq / n - mean * mean).max(0.0).sqrt();
        let area = PI * rx * sx * ry * sy;
        let f = |v: f64| if v.abs() < 10.0 && v != v.round() { prec3(v) } else { format!("{v:.1}") };
        let area_txt = if !calibrated {
            format!("{area:.0} px²")
        } else if area >= 100.0 {
            format!("{:.2} cm²", area / 100.0)
        } else {
            format!("{area:.1} mm²")
        };
        format!("Mean {}  SD {}\nMin {}  Max {}\nArea {area_txt}", f(mean), f(sd), f(min), f(max))
    }
}
