//! RM1 display memory only. A valid read does not identify the open document
//! or establish that the e-paper refresh has settled.
//! See ReMarkableOpenSDK v0.22.0, scripts/rm1_framebuffer_capture.c.
use anyhow::{ensure, Result};
use image::{DynamicImage, RgbaImage};

pub(super) const WIDTH: u32 = 1404;
pub(super) const HEIGHT: u32 = 1872;
const ROW_BYTES: usize = WIDTH as usize * 2;
const FRAME_BYTES: usize = ROW_BYTES * HEIGHT as usize;

pub(super) fn decode(raw: &[u8]) -> Result<DynamicImage> {
    ensure!(raw.len() == FRAME_BYTES, "Invalid RM1 framebuffer length");
    // Expand each channel by repeating its high bits. Preserve row order and
    // use the existing opaque RGBA overview path without the RM2 transform.
    let mut image = RgbaImage::new(WIDTH, HEIGHT);
    for (pixel, bytes) in image.pixels_mut().zip(raw.as_chunks::<2>().0) {
        let word = u16::from_le_bytes(*bytes);
        let r = (word >> 11) as u8;
        let g = ((word >> 5) & 63) as u8;
        let b = (word & 31) as u8;
        *pixel = image::Rgba([
            (r << 3) | (r >> 2),
            (g << 2) | (g >> 4),
            (b << 3) | (b >> 2),
            255,
        ]);
    }
    Ok(DynamicImage::ImageRgba8(image))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn capture() -> Result<Vec<u8>> {
    anyhow::bail!("RM1 framebuffer observation requires Linux")
}

#[cfg(target_os = "linux")]
pub(super) use linux::capture;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use anyhow::Context;
    use nix::libc::{self, c_ulong};
    use std::{
        fs::{self, File, OpenOptions},
        os::unix::{
            fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            io::AsRawFd,
        },
    };

    const DEVICE: &str = "/dev/fb0";
    const STRIDE: u32 = 2816;

    // Linux UAPI <linux/fb.h>. The two addresses are unsigned long, not
    // fixed-width integers. Keep the complete buffers for the kernel writes.
    #[repr(C)]
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    struct Fixed {
        id: [u8; 16],
        smem_start: c_ulong,
        smem_len: u32,
        kind: u32,
        type_aux: u32,
        visual: u32,
        pan_and_wrap_steps: [u16; 3],
        line_length: u32,
        mmio_start: c_ulong,
        mmio_len: u32,
        accel: u32,
        capabilities: u16,
        reserved: [u16; 2],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    struct Variable {
        xres: u32,
        yres: u32,
        xres_virtual: u32,
        yres_virtual: u32,
        xoffset: u32,
        yoffset: u32,
        bits_per_pixel: u32,
        grayscale: u32,
        // fb_bitfield: offset, length, msb_right.
        red: [u32; 3],
        green: [u32; 3],
        blue: [u32; 3],
        transp: [u32; 3],
        nonstd: u32,
        activation_and_timing: [u32; 12],
        vmode: u32,
        rotate: u32,
        colorspace: u32,
        reserved: [u32; 4],
    }

    const _: () = {
        assert!(size_of::<Fixed>() == if size_of::<c_ulong>() == 4 { 68 } else { 80 });
        assert!(size_of::<Variable>() == 160);
    };

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    struct Mode {
        fixed: Fixed,
        var: Variable,
    }

    impl Mode {
        fn sample(file: &File) -> Result<Self> {
            let node = fs::symlink_metadata(DEVICE)?;
            let opened = file.metadata()?;
            ensure!(
                opened.file_type().is_char_device()
                    && opened.rdev() == libc::makedev(29, 0)
                    && (opened.dev(), opened.ino()) == (node.dev(), node.ino()),
                "Unexpected RM1 framebuffer device"
            );
            let mut mode = Self::default();
            // SAFETY: the retained descriptor is fb0. The two get-only ioctls
            // write to distinct, initialized, ABI-sized kernel output buffers.
            unsafe {
                if libc::ioctl(file.as_raw_fd(), 0x4602, &raw mut mode.fixed) != 0 {
                    return Err(std::io::Error::last_os_error()).context("FBIOGET_FSCREENINFO");
                }
                if libc::ioctl(file.as_raw_fd(), 0x4600, &raw mut mode.var) != 0 {
                    return Err(std::io::Error::last_os_error()).context("FBIOGET_VSCREENINFO");
                }
            }
            Ok(mode)
        }

        fn validate(&self) -> Result<()> {
            let f = &self.fixed;
            let v = &self.var;
            ensure!(
                f.id.starts_with(b"mxc_epdc_fb\0")
                    && f.kind == 0 // FB_TYPE_PACKED_PIXELS
                    && f.visual == 2 // FB_VISUAL_TRUECOLOR
                    && f.line_length == STRIDE
                    && (v.xres, v.yres) == (WIDTH, HEIGHT)
                    && (v.xres_virtual, v.yres_virtual) == (1408, 3840)
                    && (v.xoffset, v.yoffset) == (0, 0)
                    && v.rotate == 1 // portrait scanout, memory is already upright
                    && v.bits_per_pixel == 16
                    && v.grayscale == 0
                    && v.nonstd == 0
                    && v.vmode & 256 == 0 // no FB_VMODE_YWRAP
                    && v.red == [11, 5, 0]
                    && v.green == [5, 6, 0]
                    && v.blue == [0, 5, 0]
                    && v.transp[0] == 0 && v.transp[1] == 0,
                "Unsupported RM1 framebuffer layout"
            );
            // With panning excluded, only compile-time dimensions enter the
            // bound. The last eight bytes of every row are never read.
            const END: u32 = (HEIGHT - 1) * STRIDE + WIDTH * 2;
            ensure!(END <= f.smem_len, "Short RM1 framebuffer allocation");
            Ok(())
        }
    }

    fn read_visible(
        mut sample: impl FnMut() -> Result<Mode>,
        mut read_row: impl FnMut(u64, &mut [u8]) -> std::io::Result<()>,
    ) -> Result<Vec<u8>> {
        let before = sample()?;
        before.validate()?;
        let mut frame = vec![0; FRAME_BYTES];
        for (index, row) in frame.as_chunks_mut::<ROW_BYTES>().0.iter_mut().enumerate() {
            let offset = index as u64 * u64::from(STRIDE);
            read_row(offset, row).context("Reading visible RM1 framebuffer row")?;
        }
        ensure!(
            sample()? == before,
            "RM1 framebuffer mode changed during capture"
        );
        Ok(frame)
    }

    pub(in crate::device::screenshot) fn capture() -> Result<Vec<u8>> {
        crate::device::require_rm1_profile()?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(DEVICE)?;
        let frame = read_visible(
            || Mode::sample(&file),
            |offset, row| file.read_exact_at(row, offset),
        )?;
        crate::device::require_rm1_profile()?;
        Ok(frame)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Read;

        fn mode() -> Mode {
            Mode {
                fixed: Fixed {
                    id: *b"mxc_epdc_fb\0\0\0\0\0",
                    smem_len: STRIDE * 3840,
                    visual: 2,
                    line_length: STRIDE,
                    ..Fixed::default()
                },
                var: Variable {
                    xres: WIDTH,
                    yres: HEIGHT,
                    xres_virtual: 1408,
                    yres_virtual: 3840,
                    rotate: 1,
                    bits_per_pixel: 16,
                    red: [11, 5, 0],
                    green: [5, 6, 0],
                    blue: [0, 5, 0],
                    ..Variable::default()
                },
            }
        }

        #[test]
        fn portrait_rows_skip_padding_and_preserve_rgb565_landmarks() {
            let end = (HEIGHT as usize - 1) * STRIDE as usize + ROW_BYTES;
            let mut memory = vec![0; end];
            for (position, value) in [
                (0, 0xf800_u16),
                (2, 0x8410),
                (ROW_BYTES - 2, 0x001f),
                (ROW_BYTES, 0xffff), // outside right edge
                (STRIDE as usize, 0x07e0),
                (end - 2, 0xffff),
            ] {
                memory[position..position + 2].copy_from_slice(&value.to_le_bytes());
            }
            let read = |bytes: &[u8]| {
                read_visible(
                    || Ok(mode()),
                    |offset, row| (&bytes[offset as usize..]).read_exact(row),
                )
            };
            let frame = read(&memory).unwrap();
            let native = decode(&frame).unwrap().into_rgba8();
            assert_eq!(native.dimensions(), (1404, 1872));
            assert_eq!(native[(0, 0)].0, [255, 0, 0, 255]);
            assert_eq!(native[(1, 0)].0, [132, 130, 132, 255]);
            assert_eq!(native[(1403, 0)].0, [0, 0, 255, 255]);
            assert_eq!(native[(0, 1)].0, [0, 255, 0, 255]);
            assert_eq!(native[(1, 1)].0, [0, 0, 0, 255]);
            assert_eq!(native[(1403, 1871)].0, [255; 4]);
            assert!(read(&memory[..end - 1]).is_err());
        }

        #[test]
        fn unsupported_mode_refuses_before_reading_pixels() {
            let changes: &[fn(&mut Mode)] = &[
                |m| m.fixed.id[0] = 0,
                |m| m.fixed.kind = 1,
                |m| m.fixed.visual = 4,
                |m| m.fixed.line_length = ROW_BYTES as u32,
                |m| m.fixed.smem_len = STRIDE * (HEIGHT - 1) + ROW_BYTES as u32 - 1,
                |m| m.var.xres = HEIGHT,
                |m| m.var.yres = WIDTH,
                |m| m.var.xres_virtual = u32::MAX,
                |m| m.var.yres_virtual = 1,
                |m| m.var.xoffset = 1,
                |m| m.var.yoffset = 1,
                |m| m.var.yoffset = u32::MAX,
                |m| m.var.rotate = 0,
                |m| m.var.rotate = 3,
                |m| m.var.bits_per_pixel = 32,
                |m| m.var.green[2] = 1,
                |m| m.var.red[0] = 0,
                |m| m.var.transp[0] = 1,
                |m| m.var.transp[1] = 1,
                |m| m.var.grayscale = 1,
                |m| m.var.nonstd = 1,
                |m| m.var.vmode = 256,
            ];
            for change in changes {
                let mut sample = mode();
                change(&mut sample);
                assert!(read_visible(|| Ok(sample), |_, _| panic!("unexpected read")).is_err());
            }
        }

        #[test]
        fn changed_mode_or_lost_device_discards_the_frame() {
            let mut shifted = mode();
            shifted.var.yoffset = 1;
            let mut moved = mode();
            moved.fixed.smem_start = 1;
            let mut rotated = mode();
            rotated.var.rotate = 2;
            for after in [Some(shifted), Some(moved), Some(rotated), None] {
                let mut samples = [Some(mode()), after].into_iter();
                assert!(read_visible(
                    || samples.next().flatten().context("Device lost"),
                    |_, _| Ok(())
                )
                .is_err());
                assert_eq!(samples.len(), 0);
            }
        }
    }
}
