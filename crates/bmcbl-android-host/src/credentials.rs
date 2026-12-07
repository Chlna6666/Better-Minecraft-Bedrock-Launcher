//! JNI adapter for application-scoped Android Keystore records.
use anyhow::Result;
use jni::objects::{GlobalRef, JByteArray, JObject, JValue};
use jni::{JNIEnv, JavaVM};

pub(crate) struct Store {
    vm: JavaVM,
    store: GlobalRef,
}

impl Store {
    pub(crate) fn new(env: &mut JNIEnv<'_>, context: &JObject<'_>) -> Result<Self> {
        let store = env.new_object(
            "org/bmcbl/android/CredentialStore",
            "(Landroid/content/Context;)V",
            &[JValue::Object(context)],
        )?;
        Ok(Self {
            vm: env.get_java_vm()?,
            store: env.new_global_ref(store)?,
        })
    }

    fn with_store<T>(
        &self,
        name: &str,
        run: impl for<'local> FnOnce(&mut JNIEnv<'local>, &JObject<'local>) -> jni::errors::Result<T>,
    ) -> Result<T> {
        let mut env = self.vm.attach_current_thread()?;
        let result = env.with_local_frame(8, |env| {
            let name = env.new_string(name)?;
            run(env, name.as_ref())
        });
        if result.is_err() && env.exception_check()? {
            env.exception_clear()?;
        }
        Ok(result?)
    }
}

impl bmcbl::android::CredentialStore for Store {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
        self.with_store(name, |env, name| {
            let value = env.call_method(self.store.as_obj(), "read", "(Ljava/lang/String;)[B", &[JValue::Object(name)])?.l()?;
            let bytes = JByteArray::from(value);
            if bytes.is_null() { return Ok(None); }
            let copied = env.convert_byte_array(&bytes)?;
            let zeros = vec![0_i8; copied.len()];
            env.set_byte_array_region(&bytes, 0, &zeros)?;
            Ok(Some(copied))
        })
    }
    fn write(&self, name: &str, secret: &[u8]) -> Result<()> {
        self.with_store(name, |env, name| {
            let data = env.byte_array_from_slice(secret)?;
            env.call_method(self.store.as_obj(), "write", "(Ljava/lang/String;[B)V",
                &[JValue::Object(name), JValue::Object(data.as_ref())])?;
            Ok(())
        })
    }
    fn delete(&self, name: &str) -> Result<()> {
        self.with_store(name, |env, name| {
            env.call_method(self.store.as_obj(), "delete", "(Ljava/lang/String;)V", &[JValue::Object(name)])?;
            Ok(())
        })
    }
}
