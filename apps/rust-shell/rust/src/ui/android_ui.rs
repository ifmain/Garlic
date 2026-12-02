use super::*;
use jni::JavaVM;
use jni::objects::{JObject, JValue};
use ndk::configuration::UiModeNight;

impl Demo {
    pub(super) fn android_theme(&self) -> ThemePreference {
        if self.android_app.config().ui_mode_night() == UiModeNight::Yes {
            ThemePreference::Dark
        } else {
            ThemePreference::Light
        }
    }

    pub(super) fn share_log(&self, text: &str) {
        let result = self.share_android_text(text);
        if result.is_err() {
            // The exported file remains available in the app's external storage.
        }
    }

    fn share_android_text(&self, text: &str) -> jni::errors::Result<()> {
        // The framework owns the VM and the activity for the lifetime of android_main.
        let vm = unsafe { JavaVM::from_raw(self.android_app.vm_as_ptr().cast())? };
        let activity = unsafe { JObject::from_raw(self.android_app.activity_as_ptr().cast()) };
        let mut env = vm.attach_current_thread()?;
        env.with_local_frame(12, |env| {
            let action = env.new_string("android.intent.action.SEND")?;
            let mime = env.new_string("text/plain")?;
            let key = env.new_string("android.intent.extra.TEXT")?;
            let body = env.new_string(text)?;
            let caption = env.new_string("Экспорт журнала Garlic")?;
            let class = env.find_class("android/content/Intent")?;
            let intent =
                env.new_object(&class, "(Ljava/lang/String;)V", &[JValue::Object(&action)])?;
            env.call_method(
                &intent,
                "setType",
                "(Ljava/lang/String;)Landroid/content/Intent;",
                &[JValue::Object(&mime)],
            )?;
            env.call_method(
                &intent,
                "putExtra",
                "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                &[JValue::Object(&key), JValue::Object(&body)],
            )?;
            let chooser = env
                .call_static_method(
                    class,
                    "createChooser",
                    "(Landroid/content/Intent;Ljava/lang/CharSequence;)Landroid/content/Intent;",
                    &[JValue::Object(&intent), JValue::Object(&caption)],
                )?
                .l()?;
            env.call_method(
                &activity,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&chooser)],
            )?;
            Ok(())
        })
    }
}

pub(super) fn copy_text(
    app: &winit::platform::android::activity::AndroidApp,
    text: &str,
) -> jni::errors::Result<()> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast())? };
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let mut env = vm.attach_current_thread()?;
    let result = env.with_local_frame(12, |env| {
        let service_name = env.new_string("clipboard")?;
        let clipboard = env
            .call_method(
                &activity,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
                &[JValue::Object(&service_name)],
            )?
            .l()?;
        let caption = env.new_string("Garlic")?;
        let body = env.new_string(text)?;
        let clip = env
            .call_static_method(
                "android/content/ClipData",
                "newPlainText",
                "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;",
                &[JValue::Object(&caption), JValue::Object(&body)],
            )?
            .l()?;
        env.call_method(
            clipboard,
            "setPrimaryClip",
            "(Landroid/content/ClipData;)V",
            &[JValue::Object(&clip)],
        )?;
        Ok(())
    });
    if result.is_err() {
        let _ = env.exception_clear();
    }
    result
}
