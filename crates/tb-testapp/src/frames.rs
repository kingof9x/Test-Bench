use std::process::ExitCode;

#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    #[arg(long, default_value_t = 60.0)]
    pub fps: f64,
    /// How long to present frames for, not counting the load time.
    #[arg(long, default_value_t = 10.0)]
    pub seconds: f64,
    /// Every this many frames, one takes 5 times as long (0 = never).
    #[arg(long, default_value_t = 0)]
    pub hitch_every: u32,
    /// Wait this long before the first frame, to imitate loading.
    #[arg(long, default_value_t = 0.0)]
    pub load_seconds: f64,
    /// Draw on the CPU, as on a PC without a graphics card.
    #[arg(long)]
    pub software: bool,
    /// Take the keyboard, to test scripted input. Esc closes the window.
    #[arg(long)]
    pub focus: bool,
}

#[cfg(not(windows))]
pub fn run(_args: &Args) -> ExitCode {
    eprintln!("The frames test needs Direct3D 11, so it only works on Windows.");
    ExitCode::from(2)
}

/// Prints "first frame at: <seconds since 1970>" to check the capture's clock against, and
/// "frames presented: <number>" at the end.
#[cfg(windows)]
pub fn run(args: &Args) -> ExitCode {
    if !(args.fps.is_finite() && args.fps > 0.0) {
        eprintln!("--fps must be more than 0.");
        return ExitCode::from(2);
    }
    let usable = |seconds: f64| (0.0..=86_400.0).contains(&seconds);
    if !usable(args.seconds) || !usable(args.load_seconds) {
        eprintln!("--seconds and --load-seconds must be between 0 and 86400.");
        return ExitCode::from(2);
    }
    match window::present_frames(args) {
        Ok(frames) => {
            println!("frames presented: {frames}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Could not present frames: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
mod window {
    use std::{
        ffi::c_void,
        hint,
        time::{Duration, Instant, SystemTime},
    };

    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM},
            Graphics::{
                Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
                Direct3D11::{
                    D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
                    ID3D11DeviceContext, ID3D11Texture2D,
                },
                Dxgi::{
                    Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS,
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
                    DXGI_PRESENT_ALLOW_TEARING, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
                    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory5, IDXGISwapChain1,
                },
            },
            System::{
                LibraryLoader::GetModuleHandleW,
                Threading::{
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE,
                    SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
                },
            },
            UI::{
                Input::KeyboardAndMouse::VK_ESCAPE,
                WindowsAndMessaging::{
                    CreateWindowExW, DefWindowProcW, DispatchMessageW, MSG, PM_REMOVE,
                    PeekMessageW, PostQuitMessage, RegisterClassExW, SPI_GETWORKAREA, SW_SHOW,
                    SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow, SystemParametersInfoW,
                    WM_DESTROY, WM_KEYDOWN, WM_QUIT, WNDCLASSEXW, WS_EX_NOACTIVATE,
                    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
                },
            },
        },
        core::{Result, w},
    };

    use super::Args;

    const WIDTH: i32 = 320;
    const HEIGHT: i32 = 180;
    const MARGIN: i32 = 16;
    /// A hitch takes this many frame times.
    const HITCH: u32 = 5;
    /// The timer can wake up this late, so the rest of the wait is spent spinning.
    const SPIN: Duration = Duration::from_millis(1);
    /// Longest wait between looks at the window's messages.
    const PUMP: Duration = Duration::from_millis(50);

    pub fn present_frames(args: &Args) -> Result<u64> {
        let started = Instant::now();
        let screen = Screen::open(args)?;
        let timer = Timer::new();
        let load = Duration::from_secs_f64(args.load_seconds);
        if !timer.wait_until(started + load) {
            return Ok(0);
        }

        // Beyond a day per frame there is nothing left to pace.
        let period = Duration::from_secs_f64((1.0 / args.fps).min(86_400.0));
        let end = Instant::now() + Duration::from_secs_f64(args.seconds);
        let mut due = Instant::now();
        let mut frames = 0u64;
        while due < end {
            if !timer.wait_until(due) {
                break;
            }
            if frames == 0 {
                let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
                println!(
                    "first frame at: {:.6}",
                    now.unwrap_or_default().as_secs_f64()
                );
            }
            screen.present(frames)?;
            frames += 1;
            let hitch = args.hitch_every > 0 && frames.is_multiple_of(args.hitch_every.into());
            due += if hitch { period * HITCH } else { period };
            // After a stall, carry on from now instead of rushing to catch up.
            due = due.max(Instant::now());
        }
        Ok(frames)
    }

    struct Screen {
        context: ID3D11DeviceContext,
        device: ID3D11Device,
        chain: IDXGISwapChain1,
        flags: DXGI_PRESENT,
    }

    impl Screen {
        fn open(args: &Args) -> Result<Self> {
            let window = open_window(args.focus)?;
            let (device, context) = open_device(args.software)?;

            // SAFETY: Creates a COM object and takes no pointers.
            let factory: IDXGIFactory5 =
                unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }?;
            let mut tearing = windows::core::BOOL(0);
            // SAFETY: The feature data is a BOOL of the given size that outlives the call.
            let checked = unsafe {
                factory.CheckFeatureSupport(
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    (&raw mut tearing).cast::<c_void>(),
                    size_of_val(&tearing) as u32,
                )
            };
            let tearing = checked.is_ok() && tearing.as_bool();

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: WIDTH as u32,
                Height: HEIGHT as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: if tearing {
                    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING
                } else {
                    DXGI_SWAP_CHAIN_FLAG(0)
                }
                .0 as u32,
                ..Default::default()
            };
            // SAFETY: The device, window and description are valid for the duration of the call.
            let chain =
                unsafe { factory.CreateSwapChainForHwnd(&device, window, &desc, None, None) }?;
            // SAFETY: The window belongs to this thread.
            unsafe { factory.MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER) }?;

            Ok(Self {
                context,
                device,
                chain,
                flags: if tearing {
                    DXGI_PRESENT_ALLOW_TEARING
                } else {
                    DXGI_PRESENT(0)
                },
            })
        }

        fn present(&self, frame: u64) -> Result<()> {
            let phase = frame as f32 * 0.01;
            let wave = |offset: f32| 0.35 + 0.25 * (phase + offset).sin();
            let colour = [wave(0.0), wave(2.1), wave(4.2), 1.0];
            let mut view = None;
            // SAFETY: Every object belongs to this device and is used on the thread that made it.
            unsafe {
                let buffer: ID3D11Texture2D = self.chain.GetBuffer(0)?;
                self.device
                    .CreateRenderTargetView(&buffer, None, Some(&mut view))?;
                if let Some(view) = &view {
                    self.context.ClearRenderTargetView(view, &colour);
                }
                self.chain.Present(0, self.flags).ok()
            }
        }
    }

    fn open_device(software: bool) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
        let open = |kind| -> Result<_> {
            let (mut device, mut context) = (None, None);
            // SAFETY: The out pointers are valid for the duration of the call.
            unsafe {
                D3D11CreateDevice(
                    None,
                    kind,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(0),
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            }?;
            device
                .zip(context)
                .ok_or_else(|| windows::Win32::Foundation::E_POINTER.into())
        };
        if software {
            return open(D3D_DRIVER_TYPE_WARP);
        }
        open(D3D_DRIVER_TYPE_HARDWARE).or_else(|error| {
            println!("no usable GPU ({error}), drawing on the CPU instead");
            open(D3D_DRIVER_TYPE_WARP)
        })
    }

    /// A small window in the bottom right corner. It only takes the keyboard when asked to.
    fn open_window(focus: bool) -> Result<HWND> {
        let class = w!("TestIng-bench test window");
        let mut area = RECT::default();
        // SAFETY: The rectangle is what SPI_GETWORKAREA writes to. If it fails the window ends up
        // in the top left corner, which is fine too.
        let _ = unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&raw mut area).cast()),
                Default::default(),
            )
        };
        // SAFETY: The class name is a static string and the window procedure has the right
        // signature. Both outlive the window.
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(on_message),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            });
            let window = CreateWindowExW(
                if focus {
                    WS_EX_TOPMOST
                } else {
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
                },
                class,
                class,
                WS_POPUP,
                (area.right - WIDTH - MARGIN).max(0),
                (area.bottom - HEIGHT - MARGIN).max(0),
                WIDTH,
                HEIGHT,
                None,
                None,
                Some(instance),
                None,
            )?;
            let _ = ShowWindow(window, if focus { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if focus {
                let _ = SetForegroundWindow(window);
            }
            Ok(window)
        }
    }

    extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: Called by Windows with a valid message for this window.
        unsafe {
            if message == WM_DESTROY {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            if message == WM_KEYDOWN && w.0 == usize::from(VK_ESCAPE.0) {
                println!("escape was pressed");
                PostQuitMessage(0);
                return LRESULT(0);
            }
            DefWindowProcW(window, message, w, l)
        }
    }

    /// Handles waiting window messages. False once the window has been closed.
    fn pump() -> bool {
        let mut message = MSG::default();
        // SAFETY: The message outlives the calls, and the windows belong to this thread.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_QUIT {
                    return false;
                }
                DispatchMessageW(&message);
            }
        }
        true
    }

    /// Sleeps to a point in time far more precisely than `thread::sleep`.
    struct Timer(Option<HANDLE>);

    impl Timer {
        fn new() -> Self {
            // SAFETY: Takes no pointers. The handle is closed on drop.
            Self(
                unsafe {
                    CreateWaitableTimerExW(
                        None,
                        None,
                        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                        TIMER_ALL_ACCESS.0,
                    )
                }
                .ok(),
            )
        }

        /// False if the window was closed in the meantime.
        fn wait_until(&self, due: Instant) -> bool {
            loop {
                if !pump() {
                    return false;
                }
                let left = due.saturating_duration_since(Instant::now());
                if left <= SPIN {
                    break;
                }
                self.sleep((left - SPIN).min(PUMP));
            }
            while Instant::now() < due {
                hint::spin_loop();
            }
            true
        }

        fn sleep(&self, time: Duration) {
            // Negative means relative, in units of 100 ns.
            let due = -((time.as_nanos() / 100) as i64);
            if let Some(timer) = self.0
                // SAFETY: The timer handle is open and the due time outlives the call.
                && unsafe { SetWaitableTimer(timer, &due, 0, None, None, false) }.is_ok()
            {
                // SAFETY: The timer handle is open and has just been set, so this returns.
                unsafe { WaitForSingleObject(timer, INFINITE) };
            } else {
                std::thread::sleep(time);
            }
        }
    }

    impl Drop for Timer {
        fn drop(&mut self) {
            if let Some(timer) = self.0 {
                // SAFETY: The handle was opened by `new` and is not used again.
                let _ = unsafe { CloseHandle(timer) };
            }
        }
    }
}
