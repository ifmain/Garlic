pub mod manager;
pub mod ui;
#[cfg(windows)]
pub mod windows_install;
#[cfg(windows)]
pub mod windows_instance;

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    let Ok((session, listener)) = manager::Session::bind() else {
        return;
    };
    let server_session = session.clone();
    std::thread::spawn(move || {
        let _ = manager::serve(listener, server_session, manager::State::new(true));
    });
    let config = app.internal_data_path();
    let export = app.external_data_path();
    let options = eframe::NativeOptions {
        android_app: Some(app),
        ..Default::default()
    };
    let _ = ui::run(session, options, config, export, None, true);
}
#[cfg(target_os = "android")] mod mobile_vpn;

#[cfg(any(target_os="android", all(test, windows)))]
mod control_route;
