use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, ERROR_IO_PENDING};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent};

use crate::writer::DdSink;

pub(super) const BLOCK_SIZE: usize = 4 * 1024 * 1024;

struct Slot {
    event: OwnedHandle,
    state: Box<UnsafeCell<OVERLAPPED>>,
    buffer: Vec<u8>,
    len: usize,
}

impl Slot {
    fn new() -> io::Result<Self> {
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            event: unsafe { OwnedHandle::from_raw_handle(event) },
            state: Box::new(UnsafeCell::new(OVERLAPPED::default())),
            buffer: vec![0; BLOCK_SIZE],
            len: 0,
        })
    }
}

pub(super) struct WindowsQueue {
    file: File,
    slots: Vec<Slot>,
    pending: VecDeque<usize>,
    next_slot: usize,
    offset: u64,
}

impl WindowsQueue {
    pub(super) fn new(file: File, depth: u8) -> io::Result<Self> {
        let slots = (0..depth).map(|_| Slot::new()).collect::<io::Result<_>>()?;
        Ok(Self {
            file,
            slots,
            pending: VecDeque::new(),
            next_slot: 0,
            offset: 0,
        })
    }

    fn complete_one(&mut self) -> io::Result<u64> {
        let index = self.pending.pop_front().unwrap();
        let slot = &self.slots[index];
        let mut transferred = 0;
        // The event is private to this operation, and TRUE waits for its completion.
        if unsafe {
            GetOverlappedResult(
                self.file.as_raw_handle(),
                slot.state.get(),
                &mut transferred,
                1,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if transferred as usize != slot.len {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "incomplete Windows DD write",
            ));
        }
        Ok(u64::from(transferred))
    }
}

impl DdSink for WindowsQueue {
    fn reader(&mut self) -> &mut dyn io::Read {
        self
    }

    fn rewind(&mut self) -> io::Result<()> {
        debug_assert!(self.pending.is_empty());
        self.offset = 0;
        Ok(())
    }

    fn submit(&mut self, data: &[u8]) -> io::Result<u64> {
        let completed = if self.pending.len() == self.slots.len() {
            self.complete_one()?
        } else {
            0
        };
        let index = self.next_slot;
        let slot = &mut self.slots[index];
        let state = operation(&slot.event, self.offset)?;
        slot.buffer[..data.len()].copy_from_slice(data);
        slot.len = data.len();
        // This slot has no pending request. Neither allocation is moved or reused
        // while the OS can access it, including on cancellation and error paths.
        let submitted = unsafe {
            slot.state.get().write(state);
            WriteFile(
                self.file.as_raw_handle(),
                slot.buffer.as_ptr(),
                data.len() as u32,
                null_mut(),
                slot.state.get(),
            )
        };
        if submitted == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
        }
        self.pending.push_back(index);
        self.next_slot = (index + 1) % self.slots.len();
        self.offset += data.len() as u64;
        Ok(completed)
    }

    fn drain(&mut self) -> io::Result<u64> {
        let mut completed = 0;
        while !self.pending.is_empty() {
            completed += self.complete_one()?;
        }
        Ok(completed)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }
}

impl io::Read for WindowsQueue {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        debug_assert!(self.pending.is_empty());
        if data.is_empty() {
            return Ok(0);
        }
        let handle = self.file.as_raw_handle();
        let state = UnsafeCell::new(operation(&self.slots[0].event, self.offset)?);
        let len = data.len().min(u32::MAX as usize) as u32;
        // Wait below before returning the borrowed buffer to the caller.
        if unsafe { ReadFile(handle, data.as_mut_ptr(), len, null_mut(), state.get()) } == 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_HANDLE_EOF) => return Ok(0),
                Some(ERROR_IO_PENDING) => {}
                _ => return Err(error),
            }
        }
        let mut transferred = 0;
        if unsafe { GetOverlappedResult(handle, state.get(), &mut transferred, 1) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
                return Ok(0);
            }
            return Err(error);
        }
        self.offset += u64::from(transferred);
        Ok(transferred as usize)
    }
}

fn operation(event: &OwnedHandle, offset: u64) -> io::Result<OVERLAPPED> {
    let mut state = OVERLAPPED {
        hEvent: event.as_raw_handle(),
        ..Default::default()
    };
    state.Anonymous.Anonymous.Offset = offset as u32;
    state.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    if unsafe { ResetEvent(state.hEvent) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(state)
}

impl Drop for WindowsQueue {
    fn drop(&mut self) {
        if !self.pending.is_empty() {
            // Cancellation is best-effort. The waits below keep both the data
            // and OVERLAPPED allocations alive until the kernel has released them.
            unsafe { CancelIoEx(self.file.as_raw_handle(), null()) };
            while !self.pending.is_empty() {
                let _ = self.complete_one();
            }
        }
    }
}
