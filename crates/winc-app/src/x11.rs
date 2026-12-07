//! X11 自绘窗口的外形与拖放时的鼠标位置。

// Xlib 调用；只读鼠标位置，不保存连接和窗口。
#![allow(unsafe_code)]

use std::os::raw::{c_int, c_uint, c_ulong};

use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;
use x11_dl::xlib::Xlib;
use x11rb::connection::Connection;
use x11rb::protocol::{
    render, shape,
    xproto::{self, ConnectionExt as _},
};
use x11rb::rust_connection::RustConnection;

x11rb::atom_manager! {
    WindowAtoms: WindowAtomCookies { _NET_WM_STATE, _NET_WM_STATE_FULLSCREEN, }
}

/// X11 自绘窗口的圆角。合成器和 ARGB visual 均可用时才启用。
pub(crate) struct Corners {
    connection: RustConnection,
    pub(crate) visual: u32,
    atoms: WindowAtoms,
    shaped: bool,
}

impl Corners {
    pub(crate) fn connect() -> Option<Self> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let selection = format!("_NET_WM_CM_S{screen}");
        let atom = connection
            .intern_atom(true, selection.as_bytes())
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == 0
            || connection
                .get_selection_owner(atom)
                .ok()?
                .reply()
                .ok()?
                .owner
                == 0
        {
            return None;
        }
        shape::query_version(&connection).ok()?.reply().ok()?;
        let formats = render::query_pict_formats(&connection).ok()?.reply().ok()?;
        let argb = formats.formats.iter().find(|f| {
            let d = &f.direct;
            f.depth == 32
                && (d.alpha_shift, d.red_shift, d.green_shift, d.blue_shift) == (24, 16, 8, 0)
                && [d.alpha_mask, d.red_mask, d.green_mask, d.blue_mask] == [255; 4]
        })?;
        let visual = formats
            .screens
            .get(screen)?
            .depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.format == argb.id)?
            .visual;
        let atoms = WindowAtoms::new(&connection).ok()?.reply().ok()?;
        Some(Self {
            connection,
            visual,
            atoms,
            shaped: false,
        })
    }

    /// 外形同时限定输入区域。包含和圆弧相交的像素，让渲染器决定其覆盖率。
    pub(crate) fn sync(&mut self, window: &Window, radius: f32) -> bool {
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::Xlib(handle) = handle.as_raw() else {
            return false;
        };
        let id = handle.window as u32;
        let size = window.inner_size();
        let r = radius * window.scale_factor() as f32;
        let (w, h) = (size.width, size.height);
        // winit 只记住应用自己请求的全屏；窗口管理器也可以从外部切换全屏。
        if r <= 0.0
            || w.max(h) > i16::MAX as u32
            || (w.min(h) as f32) < 2.0 * r.ceil()
            || self.fullscreen(id)
        {
            if self.shaped {
                let _ = shape::mask(
                    &self.connection,
                    shape::SO::SET,
                    shape::SK::BOUNDING,
                    id,
                    0,
                    0,
                    x11rb::NONE,
                );
                let _ = self.connection.flush();
                self.shaped = false;
            }
            return false;
        }
        let rows = r.ceil() as u16;
        let (w, h) = (w as u16, h as u16);
        let mut rects = Vec::with_capacity(2 * usize::from(rows) + 1);
        for y in 0..rows {
            let dy = r - f32::from(y) - 0.5;
            let inset = (r - ((r + 0.5).powi(2) - dy * dy).sqrt() - 0.5)
                .ceil()
                .max(0.0) as u16;
            for top in [y, h - y - 1] {
                rects.push(xproto::Rectangle {
                    x: inset as i16,
                    y: top as i16,
                    width: w - 2 * inset,
                    height: 1,
                });
            }
        }
        rects.push(xproto::Rectangle {
            x: 0,
            y: rows as i16,
            width: w,
            height: h - 2 * rows,
        });
        self.shaped = shape::rectangles(
            &self.connection,
            shape::SO::SET,
            shape::SK::BOUNDING,
            xproto::ClipOrdering::UNSORTED,
            id,
            0,
            0,
            &rects,
        )
        .is_ok()
            && self.connection.flush().is_ok();
        self.shaped
    }

    fn fullscreen(&self, window: u32) -> bool {
        self.connection
            .get_property(
                false,
                window,
                self.atoms._NET_WM_STATE,
                xproto::AtomEnum::ATOM,
                0,
                u32::MAX,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| {
                reply.value32().is_some_and(|mut atoms| {
                    atoms.any(|a| a == self.atoms._NET_WM_STATE_FULLSCREEN)
                })
            })
    }
}

/// 返回鼠标此刻在窗口中的位置（逻辑像素，原点在左上角）；不是 X11 窗口或取不到时返回 `None`。
///
/// 拖文件进来的过程中和松手后的 `DroppedFile` 都不带位置；该事件在松手后立即处理，此时鼠标的
/// 位置就是落点。`XQueryPointer` 在鼠标被其他程序抓住时也能查询。物理像素按窗口的缩放系数换算。
pub fn mouse_location(window: &Window) -> Option<(f32, f32)> {
    let (Ok(display), Ok(handle)) = (window.display_handle(), window.window_handle()) else {
        return None;
    };
    let (RawDisplayHandle::Xlib(display), RawWindowHandle::Xlib(handle)) =
        (display.as_raw(), handle.as_raw())
    else {
        return None;
    };
    let display = display.display?.as_ptr().cast();
    // 与 winit 共用同一份已加载的 libX11（`open` 缓存加载结果）。
    let xlib = Xlib::open().ok()?;
    let (mut root, mut child): (c_ulong, c_ulong) = (0, 0);
    let (mut root_x, mut root_y, mut x, mut y): (c_int, c_int, c_int, c_int) = (0, 0, 0, 0);
    let mut mask: c_uint = 0;
    // SAFETY: `display` 和 `handle.window` 属于仍然存活的 `window`，在主线程调用；输出参数都是
    // 可写的栈变量。
    let same_screen = unsafe {
        (xlib.XQueryPointer)(
            display,
            handle.window,
            &mut root,
            &mut child,
            &mut root_x,
            &mut root_y,
            &mut x,
            &mut y,
            &mut mask,
        )
    };
    if same_screen == 0 {
        return None;
    }
    let scale = window.scale_factor() as f32;
    Some((x as f32 / scale, y as f32 / scale))
}
