//! X11 自绘窗口的圆角外形，以及拖放时的鼠标位置。

// Xlib 调用：查询鼠标位置时借用 winit 的连接，不保存连接和窗口。圆角外形经由 x11rb 自己的
// 连接设置，不需要 unsafe。
#![allow(unsafe_code)]

use std::os::raw::{c_int, c_uint, c_ulong};

use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;
use x11_dl::xlib::Xlib;
use x11rb::connection::Connection;
use x11rb::protocol::shape;
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

x11rb::atom_manager! {
    WindowAtoms: WindowAtomCookies {
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ,
    }
}

/// X11 上应用绘制标题栏时窗口的圆角：用 SHAPE 扩展把窗口裁成圆角矩形。
///
/// 只在有合成器、SHAPE 扩展和 32 位 `TrueColor` visual 时可用。窗口须以
/// `with_transparent(true)` 创建，winit 据此选用 32 位 visual，帧的透明像素才能显示出来。
pub(crate) struct Corners {
    connection: RustConnection,
    atoms: WindowAtoms,
    /// 窗口当前是否带有圆角外形。
    shaped: bool,
}

impl Corners {
    /// 连接 X 服务器并检查所需的条件；不满足时返回 `None`，窗口保持直角。
    ///
    /// 合成器在启动后才开启或关闭时，直到窗口重新创建都保持原状。
    pub(crate) fn connect() -> Option<Self> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        // 与 winit 选用 visual 的条件相同（见 `with_transparent`）。
        let argb = connection
            .setup()
            .roots
            .get(screen)?
            .allowed_depths
            .iter()
            .any(|depth| {
                depth.depth == 32
                    && (depth.visuals.iter()).any(|v| v.class == xproto::VisualClass::TRUE_COLOR)
            });
        if !argb {
            return None;
        }
        let selection = format!("_NET_WM_CM_S{screen}");
        let atom = connection
            .intern_atom(true, selection.as_bytes())
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == x11rb::NONE {
            return None;
        }
        let owner = connection
            .get_selection_owner(atom)
            .ok()?
            .reply()
            .ok()?
            .owner;
        if owner == x11rb::NONE {
            return None;
        }
        shape::query_version(&connection).ok()?.reply().ok()?;
        let atoms = WindowAtoms::new(&connection).ok()?.reply().ok()?;
        Some(Self {
            connection,
            atoms,
            shaped: false,
        })
    }

    /// 按圆角半径 `radius`（系统逻辑像素）设置窗口外形，返回窗口是否带有圆角。
    ///
    /// 半径为 0、窗口最大化或全屏、窗口太小时恢复为矩形。外形同时限定输入区域。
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
        let rects = (r > 0.0 && !self.fills_screen(id))
            .then(|| corner_rects(size.width, size.height, r))
            .flatten();
        let Some(rects) = rects else {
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
        };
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

    /// 窗口是否最大化或全屏，按窗口管理器设置的 `_NET_WM_STATE` 判断。
    ///
    /// winit 只记住应用自己请求的全屏；窗口管理器也可以从外部切换全屏。
    fn fills_screen(&self, window: u32) -> bool {
        let reply = self
            .connection
            .get_property(
                false,
                window,
                self.atoms._NET_WM_STATE,
                xproto::AtomEnum::ATOM,
                0,
                u32::MAX,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        let Some(states) = reply.as_ref().and_then(|reply| reply.value32()) else {
            return false;
        };
        let (mut vertical, mut horizontal) = (false, false);
        for state in states {
            if state == self.atoms._NET_WM_STATE_FULLSCREEN {
                return true;
            }
            vertical |= state == self.atoms._NET_WM_STATE_MAXIMIZED_VERT;
            horizontal |= state == self.atoms._NET_WM_STATE_MAXIMIZED_HORZ;
        }
        vertical && horizontal
    }
}

/// 返回 `width` × `height` 物理像素、四角半径 `radius`（物理像素）的圆角矩形外形；半径不大于
/// 0、窗口放不下两个圆角或超出 X11 坐标范围时返回 `None`。
///
/// 外形包含与圆弧相交的像素：SHAPE 只能整像素裁切，圆弧边缘的覆盖率由渲染器的抗锯齿决定。
/// 圆角所在的每一行是一个矩形，中间的部分是一个矩形。
fn corner_rects(width: u32, height: u32, radius: f32) -> Option<Vec<xproto::Rectangle>> {
    let rows = radius.ceil();
    if radius <= 0.0
        || width.max(height) > i16::MAX as u32
        || (width.min(height) as f32) < 2.0 * rows
    {
        return None;
    }
    let (rows, width, height) = (rows as u16, width as u16, height as u16);
    let mut rects = Vec::with_capacity(2 * usize::from(rows) + 1);
    for y in 0..rows {
        // 圆心在 (radius, radius)；这一行离圆心最近的边与圆心的竖直距离为 `dy`，行内与圆相交的
        // 像素从圆在该处的横坐标所在的像素开始。
        let dy = (radius - f32::from(y) - 1.0).max(0.0);
        let inset = (radius - (radius * radius - dy * dy).sqrt()).floor() as u16;
        for top in [y, height - y - 1] {
            rects.push(xproto::Rectangle {
                x: inset as i16,
                y: top as i16,
                width: width - 2 * inset,
                height: 1,
            });
        }
    }
    rects.push(xproto::Rectangle {
        x: 0,
        y: rows as i16,
        width,
        height: height - 2 * rows,
    });
    Some(rects)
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

#[cfg(test)]
mod tests;
