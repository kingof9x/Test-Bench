// No console window behind the app. What would go there is in the log file.
#![windows_subsystem = "windows"]

use std::sync::Arc;

use eframe::egui::{ViewportBuilder, vec2};
use eframe::{NativeOptions, egui_wgpu, wgpu};
use tb_gui::backend::{Backend, StoreBackend};
use tb_gui::{App, VERSION, demo::DemoBackend, theme};

fn main() {
    let demo = std::env::args().skip(1).any(|arg| arg == "--demo");
    if !demo {
        // Without a log the app still works, so this is no reason to stop.
        match tb_store::files::start_logging("testing-bench-gui", VERSION) {
            Ok(file) => tracing::info!(file = %file.display(), "logging"),
            Err(error) => eprintln!("No log file: {error}"),
        }
    }
    if let Err(error) = run(demo) {
        tracing::error!("could not start: {error}");
        let logs = tb_store::files::log_dir()
            .map(|folder| format!("\n\nThe log files are in {}", folder.display()))
            .unwrap_or_default();
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("TestIng-bench could not start")
            .set_description(format!("{error}{logs}"))
            .show();
        std::process::exit(1);
    }
}

fn run(demo: bool) -> Result<(), String> {
    let backend: Arc<dyn Backend> = if demo {
        Arc::new(DemoBackend::new(1.0))
    } else {
        Arc::new(StoreBackend::new().map_err(|e| format!("{e:#}"))?)
    };
    // With AMD's Windows driver, DirectX 12 and Vulkan each keep a driver thread busy on a whole core
    // for as long as the window is open, which would spoil every measurement. OpenGL does not.
    let quiet = cfg!(windows) && std::env::var_os("WGPU_BACKEND").is_none();
    if quiet {
        match open_window(backend.clone(), Some(wgpu::Backends::GL)) {
            Ok(()) => return Ok(()),
            Err(error) => tracing::warn!("no window with OpenGL, trying the others: {error}"),
        }
    }
    open_window(backend, None).map_err(|error| {
        format!("The window could not be opened: {error}\n\nThis is usually a graphics driver problem. Updating the driver may help. Everything also works from the command line with testing-bench.")
    })
}

fn open_window(backend: Arc<dyn Backend>, only: Option<wgpu::Backends>) -> eframe::Result {
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    // Where there are two GPUs, stay off the one that is likely being measured. Software
    // rendering is the last resort wgpu falls back to by itself.
    setup.power_preference = wgpu::PowerPreference::LowPower;
    if let Some(backends) = only {
        setup.instance_descriptor.backends = backends;
    }
    let options = NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("TestIng-bench")
            .with_app_id("testing-bench")
            .with_inner_size(vec2(1180.0, 760.0))
            .with_min_inner_size(vec2(900.0, 560.0)),
        renderer: eframe::Renderer::Wgpu,
        centered: true,
        wgpu_options: egui_wgpu::WgpuConfiguration {
            wgpu_setup: setup.into(),
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        "TestIng-bench",
        options,
        Box::new(move |cc| {
            match &cc.wgpu_render_state {
                Some(state) => {
                    let gpu = state.adapter.get_info();
                    tracing::info!(name = gpu.name, backend = ?gpu.backend, kind = ?gpu.device_type, driver = gpu.driver_info, "drawing with");
                }
                None => tracing::warn!("no graphics adapter reported"),
            }
            theme::install(&cc.egui_ctx);
            Ok(Box::new(App::new(&cc.egui_ctx, backend)))
        }),
    )
}
