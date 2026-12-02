# Garlic Rust client preview

On Windows run `./apps/rust-shell/build.ps1 -Platform windows` with Rust, the x86_64-pc-windows-gnullvm target and its linker installed. For Android use `-Platform android`, the three Android Rust targets, JDK, Android SDK 35, build-tools 35.0.0 and NDK 27.3.13750724. Set ANDROID_HOME to the SDK path. Release signing additionally requires GARLIC_ANDROID_KEYSTORE and GARLIC_ANDROID_STORE_PASSWORD.

This preview supports subscription and device management. The route and connection screens still include simulated state. Keep an existing working tunnel for network access.
