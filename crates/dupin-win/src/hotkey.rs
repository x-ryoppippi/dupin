use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, RegisterHotKey, UnregisterHotKey,
    WM_HOTKEY, WM_QUIT,
};

const HOTKEY_ID: i32 = 1;
const MOD_ALT: u32 = 0x0001;
const MOD_CONTROL: u32 = 0x0002;
const MOD_SHIFT: u32 = 0x0004;
const MOD_WIN: u32 = 0x0008;
const MOD_NOREPEAT: u32 = 0x4000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Modifiers(u32);

impl Modifiers {
    pub const ALT: Self = Self(MOD_ALT);
    pub const CONTROL: Self = Self(MOD_CONTROL);
    pub const SHIFT: Self = Self(MOD_SHIFT);
    pub const WINDOWS: Self = Self(MOD_WIN);

    fn bits(self) -> u32 {
        self.0 | MOD_NOREPEAT
    }
}

impl std::ops::BitOr for Modifiers {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hotkey {
    pub modifiers: Modifiers,
    pub virtual_key: u32,
}

impl Hotkey {
    pub const fn new(modifiers: Modifiers, virtual_key: u32) -> Self {
        Self {
            modifiers,
            virtual_key,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HotkeyError {
    InvalidVirtualKey,
    Win32 { operation: &'static str, code: u32 },
    ListenerStopped,
}

impl std::fmt::Display for HotkeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidVirtualKey => f.write_str("the virtual key must be nonzero"),
            Self::Win32 { operation, code } => write!(f, "{operation} failed with code {code}"),
            Self::ListenerStopped => f.write_str("the hotkey listener stopped"),
        }
    }
}

impl std::error::Error for HotkeyError {}

pub struct HotkeyListener {
    events: Receiver<Result<(), HotkeyError>>,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl HotkeyListener {
    pub fn register(hotkey: Hotkey) -> Result<Self, HotkeyError> {
        if hotkey.virtual_key == 0 {
            return Err(HotkeyError::InvalidVirtualKey);
        }

        let (events_sender, events) = mpsc::channel();
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("dupin-win-hotkey".into())
            .spawn(move || listen(hotkey, events_sender, ready_sender))
            .map_err(|error| HotkeyError::Win32 {
                operation: "starting the hotkey listener",
                code: error.raw_os_error().unwrap_or_default() as u32,
            })?;

        let thread_id = match ready_receiver.recv() {
            Ok(Ok(thread_id)) => thread_id,
            Ok(Err(error)) => {
                let _ = thread.join();
                return Err(error);
            }
            Err(_) => {
                let _ = thread.join();
                return Err(HotkeyError::ListenerStopped);
            }
        };

        Ok(Self {
            events,
            thread_id,
            thread: Some(thread),
        })
    }

    pub fn recv(&self) -> Result<(), HotkeyError> {
        self.events.recv().unwrap_or(Err(HotkeyError::ListenerStopped))
    }

    pub fn try_recv(&self) -> Result<Option<()>, HotkeyError> {
        match self.events.try_recv() {
            Ok(result) => result.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(HotkeyError::ListenerStopped),
        }
    }
}

impl Drop for HotkeyListener {
    fn drop(&mut self) {
        // SAFETY: The thread ID belongs to the listener whose queue was created before registration.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn listen(
    hotkey: Hotkey,
    events: mpsc::Sender<Result<(), HotkeyError>>,
    ready: SyncSender<Result<u32, HotkeyError>>,
) {
    // SAFETY: A zeroed MSG is valid; PeekMessageW initializes it and creates this thread's queue.
    let thread_id = unsafe {
        let mut message = std::mem::zeroed::<MSG>();
        PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };

    // SAFETY: Null HWND registers the ID on this thread; modifiers and key are Win32 hotkey values.
    let registered = unsafe {
        RegisterHotKey(
            std::ptr::null_mut(),
            HOTKEY_ID,
            hotkey.modifiers.bits(),
            hotkey.virtual_key,
        )
    };
    if registered == 0 {
        let _ = ready.send(Err(HotkeyError::Win32 {
            operation: "RegisterHotKey",
            // SAFETY: GetLastError reads the calling thread's last-error value.
            code: unsafe { GetLastError() },
        }));
        return;
    }

    if ready.send(Ok(thread_id)).is_err() {
        // SAFETY: This thread owns the registered ID and removes it before exiting.
        unsafe { UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID) };
        return;
    }

    loop {
        let mut message = std::mem::MaybeUninit::<MSG>::uninit();
        // SAFETY: GetMessageW writes MSG when it returns a positive result.
        let result = unsafe { GetMessageW(message.as_mut_ptr(), std::ptr::null_mut(), 0, 0) };
        if result == 0 {
            break;
        }
        if result < 0 {
            let _ = events.send(Err(HotkeyError::Win32 {
                operation: "GetMessageW",
                // SAFETY: GetLastError reads the calling thread's last-error value.
                code: unsafe { GetLastError() },
            }));
            break;
        }
        // SAFETY: A positive GetMessageW result means it initialized the MSG structure.
        let message = unsafe { message.assume_init() };
        if message.message == WM_HOTKEY
            && message.wParam == HOTKEY_ID as usize
            && events.send(Ok(())).is_err()
        {
            break;
        }
    }

    // SAFETY: This thread owns the registered ID and removes it before exiting.
    unsafe { UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID) };
}
