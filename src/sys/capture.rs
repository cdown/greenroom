use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACKNESS, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, GdiFlush, GetDC, GetDIBits, HBITMAP, HDC, PatBlt, ReleaseDC,
    SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_PER_MONITOR_AWARE, GetAwarenessFromDpiAwarenessContext, GetDpiForWindow,
    GetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::PW_RENDERFULLCONTENT;
use windows::core::{Error, Owned, Result};

use crate::{Capture, Window};

struct MemoryDc(HDC);

impl MemoryDc {
    fn new() -> Result<Self> {
        // SAFETY: A null source creates a memory DC compatible with the current screen.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(Error::new(E_FAIL, "failed to create a memory DC"));
        }
        Ok(Self(dc))
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: CreateCompatibleDC returned this DC on the current thread.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

fn dib_pixels(width: i32, height: i32) -> Option<usize> {
    let count = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    if count == 0 {
        return None;
    }
    let bytes = count.checked_mul(size_of::<u32>())?;
    // The image size must fit both a DWORD in BITMAPINFOHEADER and a Rust slice.
    u32::try_from(bytes).ok()?;
    isize::try_from(bytes).ok()?;
    Some(count)
}

struct Bitmap {
    handle: Owned<HBITMAP>,
    width: i32,
    height: i32,
    nr_pixels: usize,
}

impl Bitmap {
    fn new(bounds: RECT) -> Result<Self> {
        let invalid_size = || Error::new(E_INVALIDARG, "invalid capture dimensions");
        let width = bounds
            .right
            .checked_sub(bounds.left)
            .ok_or_else(invalid_size)?;
        let height = bounds
            .bottom
            .checked_sub(bounds.top)
            .ok_or_else(invalid_size)?;
        let nr_pixels = dib_pixels(width, height).ok_or_else(invalid_size)?;

        // A new memory DC has a monochrome bitmap selected. Use the screen to get a colour one.
        // SAFETY: A null window borrows the screen DC on this thread.
        let screen = unsafe { GetDC(None) };
        if screen.is_invalid() {
            return Err(Error::new(E_FAIL, "failed to get the screen DC"));
        }
        // SAFETY: The screen DC is live and both dimensions are positive.
        let bitmap = unsafe { CreateCompatibleBitmap(screen, width, height) };
        // SAFETY: This matches GetDC on the same thread with the same null window.
        unsafe { ReleaseDC(None, screen) };
        if bitmap.is_invalid() {
            return Err(Error::new(E_FAIL, "failed to create a capture bitmap"));
        }
        // SAFETY: CreateCompatibleBitmap returned a new bitmap for DeleteObject.
        let handle = unsafe { Owned::new(bitmap) };
        Ok(Self {
            handle,
            width,
            height,
            nr_pixels,
        })
    }

    fn paint(&self, dc: &MemoryDc, window: Window) -> Result<()> {
        // SAFETY: The bitmap is compatible with the DC and isn't selected elsewhere.
        let previous = unsafe { SelectObject(dc.0, (*self.handle).into()) };
        if previous.is_invalid() {
            return Err(Error::new(E_FAIL, "failed to select the capture bitmap"));
        }
        let result = self.print(dc, window);
        // SAFETY: previous is the original stock bitmap of this DC. GetDIBits needs
        // our bitmap deselected, including when the window procedure changed the DC.
        let removed = unsafe { SelectObject(dc.0, previous) };
        if removed != (*self.handle).into() {
            return Err(Error::new(E_FAIL, "capture bitmap changed during painting"));
        }
        result
    }

    fn print(&self, dc: &MemoryDc, window: Window) -> Result<()> {
        // The window procedure may leave parts of the bitmap untouched.
        // SAFETY: The bitmap selected above covers the whole rectangle.
        unsafe { PatBlt(dc.0, 0, 0, self.width, self.height, BLACKNESS) }.ok()?;
        // SAFETY: Finish this thread's drawing before another thread paints into the DC.
        unsafe { GdiFlush() }.ok()?;
        let hwnd = super::checked_handle(window)?;
        // SAFETY: The DC and bitmap stay live across this synchronous call. The window
        // procedure may re-enter us, so we hold no locks or references to the pixels.
        if !unsafe { PrintWindow(hwnd, dc.0, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)) }.as_bool() {
            return Err(Error::new(E_FAIL, "PrintWindow failed"));
        }
        Ok(())
    }

    fn pixels(&self, dc: &MemoryDc) -> Result<Vec<u32>> {
        let mut pixels = Vec::<u32>::new();
        pixels
            .try_reserve_exact(self.nr_pixels)
            .map_err(|_| Error::from_hresult(E_OUTOFMEMORY))?;
        pixels.resize(self.nr_pixels, 0);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>())
                    .expect("BUG: BITMAPINFOHEADER exceeds a DWORD"),
                biWidth: self.width,
                biHeight: -self.height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: The bitmap is deselected. Top-down 32-bit BI_RGB needs no palette or
        // row padding. The buffer holds one DWORD per pixel and starts on a DWORD boundary.
        let rows = unsafe {
            GetDIBits(
                dc.0,
                *self.handle,
                0,
                self.height.cast_unsigned(),
                Some(pixels.as_mut_ptr().cast()),
                &raw mut info,
                DIB_RGB_COLORS,
            )
        };
        if rows != self.height {
            return Err(Error::new(E_FAIL, "incomplete capture bitmap"));
        }
        Ok(pixels)
    }
}

fn visible_frame(window: HWND, window_bounds: RECT) -> RECT {
    // DWM always returns physical pixels. GetWindowRect may scale its coordinates.
    // SAFETY: Windows returns this thread's DPI context by value.
    let context = unsafe { GetThreadDpiAwarenessContext() };
    // SAFETY: The context belongs to the calling thread.
    if unsafe { GetAwarenessFromDpiAwarenessContext(context) } != DPI_AWARENESS_PER_MONITOR_AWARE {
        return window_bounds;
    }
    let mut frame = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes one RECT and we supply its exact size.
    let result = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut frame).cast(),
            u32::try_from(size_of::<RECT>()).expect("BUG: RECT exceeds a DWORD"),
        )
    };
    result.map_or(window_bounds, |()| crop(window_bounds, frame))
}

fn crop(bounds: RECT, frame: RECT) -> RECT {
    if frame.left >= bounds.left
        && frame.top >= bounds.top
        && frame.right <= bounds.right
        && frame.bottom <= bounds.bottom
        && frame.right > frame.left
        && frame.bottom > frame.top
    {
        frame
    } else {
        bounds
    }
}

pub(crate) fn capture(target: Window) -> Result<Capture> {
    let window = target.bounds()?;
    let bounds = visible_frame(super::checked_handle(target)?, window);
    let bitmap = Bitmap::new(window)?;
    let dc = MemoryDc::new()?;
    bitmap.paint(&dc, target)?;
    let handle = super::checked_handle(target)?;
    // SAFETY: Windows checks the handle and returns zero if the window has gone away.
    let dpi = unsafe { GetDpiForWindow(handle) };
    if dpi == 0 {
        return Err(Error::new(E_FAIL, "failed to query window DPI"));
    }
    // PrintWindow can reset the DC origin, so crop only after painting.
    let rgba = rgba(&bitmap.pixels(&dc)?, window, bounds)?;
    Ok(Capture { bounds, dpi, rgba })
}

fn rgba(pixels: &[u32], window: RECT, frame: RECT) -> Result<Vec<u8>> {
    let width = frame.right.abs_diff(frame.left) as usize;
    let height = frame.bottom.abs_diff(frame.top) as usize;
    let left = frame.left.abs_diff(window.left) as usize;
    let top = frame.top.abs_diff(window.top) as usize;
    let stride = window.right.abs_diff(window.left) as usize;
    let mut image = Vec::new();
    image
        .try_reserve_exact(width * height * size_of::<u32>())
        .map_err(|_| Error::from_hresult(E_OUTOFMEMORY))?;
    for row in pixels.chunks_exact(stride).skip(top).take(height) {
        for pixel in &row[left..left + width] {
            let [blue, green, red, _] = pixel.to_le_bytes();
            image.extend([red, green, blue, 255]);
        }
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_empty_and_oversized_bitmaps() {
        assert_eq!(dib_pixels(3, 2), Some(6));
        assert_eq!(dib_pixels(0, 1), None);
        assert_eq!(dib_pixels(1, -1), None);
        assert_eq!(dib_pixels(32_768, 32_768), None);
        assert_eq!(dib_pixels(i32::MAX, i32::MAX), None);
        let overflow = RECT {
            left: i32::MIN,
            right: i32::MAX,
            top: 0,
            bottom: 2,
        };
        assert!(Bitmap::new(overflow).is_err());
        if usize::BITS == 32 {
            assert_eq!(dib_pixels(32_768, 16_384), None);
            assert_eq!(dib_pixels(65_536, 65_536), None);
        }
    }

    #[test]
    fn failed_paint_restores_original_bitmap() -> Result<()> {
        use windows::Win32::Graphics::Gdi::{GetCurrentObject, OBJ_BITMAP};

        let bounds = RECT {
            left: 0,
            top: 0,
            right: 2,
            bottom: 2,
        };
        let bitmap = Bitmap::new(bounds)?;
        let dc = MemoryDc::new()?;
        // SAFETY: The DC stays live and owns the original stock bitmap.
        let selected = || unsafe { GetCurrentObject(dc.0, OBJ_BITMAP) };
        let original = selected();
        let gone = Window {
            handle: HWND::default(),
            process_id: std::process::id(),
        };
        assert!(bitmap.paint(&dc, gone).is_err());
        assert_eq!(selected(), original);
        Ok(())
    }

    #[test]
    fn crop_visible_frame_and_convert_bgra_to_rgba() {
        let window = RECT {
            left: -5,
            top: -2,
            right: -2,
            bottom: 1,
        };
        let frame = RECT {
            left: -4,
            top: -1,
            right: -2,
            bottom: 1,
        };
        assert_eq!(crop(window, frame), frame);
        assert_eq!(crop(window, RECT { top: -3, ..frame }), window);
        assert_eq!(crop(window, RECT { right: -4, ..frame }), window);
        let pixels: Vec<_> = (0..9).map(|v| u32::from_le_bytes([v, 2, 3, 0])).collect();
        assert_eq!(
            rgba(&pixels, window, frame).unwrap(),
            [3, 2, 4, 255, 3, 2, 5, 255, 3, 2, 7, 255, 3, 2, 8, 255]
        );
    }
}
