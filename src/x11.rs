//! Pictures of an X11 screen through shared memory. xcap sends them through a socket, too slowly for 60 fps.
use image::RgbaImage;
use std::{error::Error, ptr};
use xcap::Monitor;
use xcb::{Connection, Extension, shm, x};

pub struct Grabber {
    connection: Connection,
    root: x::Window,
    segment: shm::Seg,
    memory: *const u8,
    area: (i16, i16, u16, u16),
}

// The memory belongs to this value alone, whatever thread it is on.
unsafe impl Send for Grabber {}

impl Grabber {
    /// Fails for unusual screens and for servers on other computers. xcap can do those.
    pub fn new(monitor: &Monitor) -> Result<Self, Box<dyn Error>> {
        // Positions are in scaled units, which do not lead back to exact pixels.
        if monitor.scale_factor()? != 1.0 {
            return Err("scaled".into());
        }
        let area = (
            monitor.x()?.try_into()?,
            monitor.y()?.try_into()?,
            monitor.width()?.try_into()?,
            monitor.height()?.try_into()?,
        );
        let (connection, screen) =
            Connection::connect_with_extensions(None, &[Extension::Shm], &[])?;
        let setup = connection.get_setup();
        let screen = setup.roots().nth(screen as usize).ok_or("no screen")?;
        let depth = screen.root_depth();
        let four_bytes = |f: &x::Format| f.depth() == depth && f.bits_per_pixel() == 32;
        if depth != 24
            || !setup.pixmap_formats().iter().any(four_bytes)
            || setup.image_byte_order() != x::ImageOrder::LsbFirst
        {
            return Err("not BGRX".into());
        }
        let (root, segment) = (screen.root(), connection.generate_id());
        let size = area.2 as usize * area.3 as usize * 4;
        // SAFETY: a new segment of this size, checked before use and unmapped in `drop`.
        let (id, memory) = unsafe {
            let id = libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600);
            if id < 0 {
                return Err("no shared memory".into());
            }
            (id, libc::shmat(id, ptr::null(), 0))
        };
        let attach = shm::Attach {
            shmseg: segment,
            shmid: id as u32,
            read_only: false,
        };
        let attached = connection.send_and_check_request(&attach);
        // SAFETY: the segment now goes away with its last user, even after a crash.
        unsafe { libc::shmctl(id, libc::IPC_RMID, ptr::null_mut()) };
        if memory as isize == -1 {
            return Err("no shared memory".into());
        }
        let grabber = Self {
            connection,
            root,
            segment,
            memory: memory as *const u8,
            area,
        };
        attached?;
        Ok(grabber)
    }

    pub fn grab(&self) -> Result<RgbaImage, Box<dyn Error>> {
        let (x, y, width, height) = self.area;
        let request = self.connection.send_request(&shm::GetImage {
            drawable: x::Drawable::Window(self.root),
            x,
            y,
            width,
            height,
            plane_mask: u32::MAX,
            format: x::ImageFormat::ZPixmap as u8,
            shmseg: self.segment,
            offset: 0,
        });
        self.connection.wait_for_reply(request)?;
        let size = width as usize * height as usize * 4;
        // SAFETY: the segment has this size, and the server writes to it only before it replies.
        let shared = unsafe { std::slice::from_raw_parts(self.memory, size) };
        let mut pixels = vec![0; size];
        // One thread would need 20 ms for a 4K screen.
        let part = (size / 16 + 1) * 4;
        std::thread::scope(|scope| {
            for (from, to) in shared.chunks(part).zip(pixels.chunks_mut(part)) {
                scope.spawn(|| {
                    for (from, to) in from.as_chunks::<4>().0.iter().zip(to.as_chunks_mut().0) {
                        *to = [from[2], from[1], from[0], 255];
                    }
                });
            }
        });
        Ok(RgbaImage::from_raw(width.into(), height.into(), pixels).ok_or("wrong size")?)
    }
}

impl Drop for Grabber {
    fn drop(&mut self) {
        // SAFETY: mapped in `new`, and no picture borrows from it.
        unsafe { libc::shmdt(self.memory.cast()) };
    }
}
