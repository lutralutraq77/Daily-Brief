//! The native half of `Brief.kt`: text in, JSON text out.

use dailybrief::android;
use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::{JNI_FALSE, jboolean, jstring};

/// Read a string from Kotlin. An unreadable one counts as empty.
fn text(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(Into::into).unwrap_or_default()
}

/// Hand a string to Kotlin, or null with an OutOfMemoryError pending.
fn reply(env: &JNIEnv, s: &str) -> jstring {
    env.new_string(s).map_or(std::ptr::null_mut(), JString::into_raw)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_danny_dailybrief_Native_status(
    mut env: JNIEnv,
    _: JClass,
    home: JString,
) -> jstring {
    let home = text(&mut env, &home);
    reply(&env, &android::status(&home))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_danny_dailybrief_Native_seedConfig(
    mut env: JNIEnv,
    _: JClass,
    home: JString,
) -> jboolean {
    match text(&mut env, &home) {
        home if home.is_empty() => JNI_FALSE,
        home => android::seed_config(&home).into(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_danny_dailybrief_Native_setCity(
    mut env: JNIEnv,
    _: JClass,
    home: JString,
    city: JString,
) -> jstring {
    let (home, city) = (text(&mut env, &home), text(&mut env, &city));
    reply(&env, &android::set_city(&home, &city))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_danny_dailybrief_Native_runBrief(
    mut env: JNIEnv,
    _: JClass,
    home: JString,
) -> jstring {
    let home = text(&mut env, &home);
    reply(&env, &android::run_brief(&home))
}
