//! Draws into a 32-bit bitmap with per-pixel alpha: flat rectangles and solid text.
//! All coordinates are 96-DPI units.

use std::{ffi::c_void, mem::zeroed, ptr::null_mut};

use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT, SIZE},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA},
};

use crate::unity::wide;

pub type Color = (u8, u8, u8);

struct Bitmap {
    dc: HDC,
    handle: HBITMAP,
    original: HGDIOBJ,
    bits: *mut u32,
}

impl Bitmap {
    unsafe fn new(width: i32, height: i32) -> Bitmap {
        let mut info: BITMAPINFO = zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height; // top-down rows
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let dc = CreateCompatibleDC(null_mut());
        let mut bits: *mut c_void = null_mut();
        let handle = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let original = SelectObject(dc, handle);
        Bitmap { dc, handle, original, bits: bits.cast() }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.original);
            DeleteObject(self.handle);
            DeleteDC(self.dc);
        }
    }
}

unsafe fn font(height: i32, weight: u32, face: &str) -> HFONT {
    CreateFontW(
        -height, 0, 0, 0, weight as i32, 0, 0, 0,
        DEFAULT_CHARSET as u32, 0, 0, ANTIALIASED_QUALITY as u32, 0, wide(face).as_ptr(),
    )
}

pub struct Canvas {
    width: i32,
    height: i32,
    dpi: i32,
    image: Bitmap,
    /// Text is drawn here in white first; its brightness becomes the glyph coverage.
    mask: Bitmap,
}

impl Canvas {
    pub fn new(width: i32, height: i32, dpi: i32) -> Canvas {
        let (width, height) = (width * dpi / 96, height * dpi / 96);
        unsafe { Canvas { width, height, dpi, image: Bitmap::new(width, height), mask: Bitmap::new(width, height) } }
    }

    fn at(&self, value: i32) -> i32 {
        value * self.dpi / 96
    }

    /// Paints `color` over one pixel. The image holds premultiplied alpha.
    fn blend(&mut self, x: i32, y: i32, color: Color, alpha: u32) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height || alpha == 0 {
            return;
        }
        unsafe {
            let pixel = self.image.bits.add((y * self.width + x) as usize);
            let old = *pixel;
            let keep = 255 - alpha;
            let mix = |new: u32, shift: u32| (new * alpha + ((old >> shift) & 0xFF) * keep + 127) / 255;
            let a = mix(255, 24);
            *pixel = (a << 24) | (mix(color.0 as u32, 16) << 16) | (mix(color.1 as u32, 8) << 8) | mix(color.2 as u32, 0);
        }
    }

    pub fn fill(&mut self, x: i32, y: i32, width: i32, height: i32, color: Color, alpha: u8) {
        for row in self.at(y)..self.at(y + height) {
            for column in self.at(x)..self.at(x + width) {
                self.blend(column, row, color, alpha as u32);
            }
        }
    }

    /// One line of text, vertically centred on `middle`.
    pub fn text(&mut self, text: &str, x: i32, middle: i32, width: i32, size: i32, weight: u32, face: &str, color: Color) {
        let mut rect = RECT {
            left: self.at(x),
            top: self.at(middle - size),
            right: self.at(x + width),
            bottom: self.at(middle + size),
        };
        let area = rect;
        unsafe {
            let font = font(self.at(size), weight, face);
            let old = SelectObject(self.mask.dc, font);
            FillRect(self.mask.dc, &area, GetStockObject(BLACK_BRUSH));
            SetBkMode(self.mask.dc, TRANSPARENT as i32);
            SetTextColor(self.mask.dc, 0x00FF_FFFF);
            let text = wide(text);
            DrawTextW(self.mask.dc, text.as_ptr(), -1, &mut rect, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            GdiFlush();
            SelectObject(self.mask.dc, old);
            DeleteObject(font);
        }
        for row in area.top.max(0)..area.bottom.min(self.height) {
            for column in area.left.max(0)..area.right.min(self.width) {
                let coverage = unsafe { *self.mask.bits.add((row * self.width + column) as usize) } & 0xFF;
                self.blend(column, row, color, coverage);
            }
        }
    }

    /// Puts the finished image on the layered window.
    pub fn present(&self, hwnd: HWND) {
        let size = SIZE { cx: self.width, cy: self.height };
        let origin = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(hwnd, null_mut(), std::ptr::null(), &size, self.image.dc, &origin, 0, &blend, ULW_ALPHA);
        }
    }
}
