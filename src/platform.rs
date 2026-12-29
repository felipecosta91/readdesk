//! Diferenças entre sistemas: permissões, avisos e início automático.

use anyhow::{Context, Result};

/// Permissões exigidas pelo macOS para mostrar e controlar a tela.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Permissions {
    pub screen: bool,
    pub input: bool,
}

#[cfg(target_os = "macos")]
mod mac {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        pub fn CGPreflightScreenCaptureAccess() -> bool;
        pub fn CGRequestScreenCaptureAccess() -> bool;
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        pub fn AXIsProcessTrusted() -> u8;
    }
}

#[cfg(target_os = "macos")]
pub fn permissions() -> Permissions {
    unsafe { Permissions { screen: mac::CGPreflightScreenCaptureAccess(), input: mac::AXIsProcessTrusted() != 0 } }
}

#[cfg(not(target_os = "macos"))]
pub fn permissions() -> Permissions {
    Permissions { screen: true, input: true }
}

/// Abre a tela de Ajustes certa. O pedido em si faz o app aparecer na lista.
#[cfg(target_os = "macos")]
pub fn request_screen() {
    unsafe { mac::CGRequestScreenCaptureAccess() };
    open_settings("Privacy_ScreenCapture");
}

#[cfg(target_os = "macos")]
pub fn request_input() {
    // Criar o injetor dispara o pedido do sistema.
    drop(enigo::Enigo::new(&enigo::Settings::default()));
    open_settings("Privacy_Accessibility");
}

#[cfg(target_os = "macos")]
fn open_settings(pane: &str) {
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
    let _ = std::process::Command::new("open").arg(url).spawn();
}

#[cfg(not(target_os = "macos"))]
pub fn request_screen() {}
#[cfg(not(target_os = "macos"))]
pub fn request_input() {}

pub fn is_wayland() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Notificação do sistema. `body` pode conter nomes vindos da rede.
pub fn notify(body: &str) {
    let body = body.to_string();
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            // O texto vai como argumento, nunca dentro do script.
            let _ = std::process::Command::new("osascript")
                .args(["-e", "on run argv", "-e", "display notification (item 1 of argv) with title \"Redesk\""])
                .args(["-e", "end run", "--", &body])
                .output();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let body = body.replace('&', "&amp;").replace('<', "&lt;");
            let _ = notify_rust::Notification::new().appname("Redesk").summary("Redesk").body(&body).show();
        }
    });
}

/// Verdadeiro quando rodando a partir de um local instalado, e não de um
/// executável portátil ou de desenvolvimento.
pub fn is_installed() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    if cfg!(target_os = "macos") {
        let path = exe.to_string_lossy();
        path.contains("/Applications/") && path.contains(".app/")
    } else if cfg!(windows) {
        exe.with_file_name("unins000.exe").exists()
    } else {
        exe.starts_with("/usr/bin")
    }
}

pub fn set_autostart(enabled: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    let auto = auto_launch::AutoLaunchBuilder::new()
        .set_app_name("Redesk")
        .set_app_path(&exe.to_string_lossy())
        .set_macos_launch_mode(auto_launch::MacOSLaunchMode::LaunchAgent)
        .set_windows_enable_mode(auto_launch::WindowsEnableMode::CurrentUser)
        .set_args(&["--background"])
        .build()
        .context("início automático indisponível")?;
    if enabled {
        auto.enable().context("não foi possível ativar o início automático")?;
    } else if auto.is_enabled().unwrap_or(false) {
        auto.disable().context("não foi possível desativar o início automático")?;
    }
    Ok(())
}

/// Descobre qual tecla física produz cada caractere no layout deste Mac, para
/// que um atalho pedido pelo caractere funcione em QWERTY, ABNT2, AZERTY etc.
#[cfg(target_os = "macos")]
pub mod mac_layout {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::OnceLock;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        static kTISPropertyUnicodeKeyLayoutData: *const c_void;
        fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
        fn TISGetInputSourceProperty(source: *mut c_void, key: *const c_void) -> *const c_void;
        fn LMGetKbdType() -> u8;
        fn UCKeyTranslate(
            layout: *const c_void,
            key: u16,
            action: u16,
            modifiers: u32,
            keyboard: u32,
            options: u32,
            dead: *mut u32,
            max: usize,
            len: *mut usize,
            out: *mut u16,
        ) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
        fn CFRelease(value: *const c_void);
    }

    static KEYS: OnceLock<HashMap<char, u16>> = OnceLock::new();

    /// O macOS só permite esta consulta na thread principal.
    pub fn load() {
        KEYS.get_or_init(|| unsafe { read() });
    }

    pub fn keycode(c: char) -> Option<u16> {
        KEYS.get()?.get(&c).copied()
    }

    unsafe fn read() -> HashMap<char, u16> {
        const ACTION_DISPLAY: u16 = 3;
        const NO_DEAD_KEYS: u32 = 1;
        let mut keys = HashMap::new();
        unsafe {
            let source = TISCopyCurrentKeyboardLayoutInputSource();
            if source.is_null() {
                return keys;
            }
            let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
            if !data.is_null() {
                let layout = CFDataGetBytePtr(data).cast::<c_void>();
                for shift in [0u32, 2] {
                    // Teclas do bloco principal; as do teclado numérico ficam de fora.
                    for key in (0..=50u16).filter(|k| ![36, 48].contains(k)) {
                        let (mut dead, mut len, mut out) = (0u32, 0usize, [0u16; 4]);
                        let status = UCKeyTranslate(
                            layout,
                            key,
                            ACTION_DISPLAY,
                            shift,
                            u32::from(LMGetKbdType()),
                            NO_DEAD_KEYS,
                            &mut dead,
                            out.len(),
                            &mut len,
                            out.as_mut_ptr(),
                        );
                        if status == 0
                            && len == 1
                            && let Some(c) = char::from_u32(u32::from(out[0])).filter(|c| !c.is_control())
                        {
                            keys.entry(c).or_insert(key);
                        }
                    }
                }
            }
            CFRelease(source);
        }
        keys
    }
}

/// Chamar na thread principal, antes de criar janelas.
pub fn init() {
    #[cfg(target_os = "macos")]
    mac_layout::load();
    // Sem isto as coordenadas do mouse saem erradas em telas com escala.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::*;
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}
