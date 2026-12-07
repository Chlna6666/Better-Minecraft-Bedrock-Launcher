use anyhow::{Result, anyhow};
use bmcbl::android::packages::{Inspection, Installed, LaunchOutcome, Reader};
use jni::objects::{GlobalRef, JObject, JObjectArray, JString, JValue};
use jni::{JNIEnv, JavaVM};
use std::path::Path;

pub(crate) struct Packages {
    vm: JavaVM,
    reader: GlobalRef,
}

impl Packages {
    pub(crate) fn new(env: &mut JNIEnv<'_>, context: &JObject<'_>) -> Result<Self> {
        let reader = env.new_object(
            "org/bmcbl/android/GamePackages",
            "(Landroid/content/Context;)V",
            &[JValue::Object(context)],
        )?;
        Ok(Self {
            vm: env.get_java_vm()?,
            reader: env.new_global_ref(reader)?,
        })
    }

    fn query<T>(
        &self,
        run: impl for<'a> FnOnce(&mut JNIEnv<'a>, &JObject<'a>) -> jni::errors::Result<T>,
    ) -> Result<T> {
        let mut env = self.vm.attach_current_thread()?;
        let result = env.with_local_frame(16, |env| run(env, self.reader.as_obj()));
        if result.is_err() && env.exception_check()? {
            env.exception_describe()?;
            env.exception_clear()?;
        }
        Ok(result?)
    }
}

impl Reader for Packages {
    fn installed(&self) -> Result<Option<Installed>> {
        self.query(|env, reader| {
            let value = env
                .call_method(reader, "installed", "()[Ljava/lang/String;", &[])?
                .l()?;
            if value.is_null() {
                return Ok(None);
            }
            let values = JObjectArray::from(value);
            let mut read = |i| -> jni::errors::Result<String> {
                let value = JString::from(env.get_object_array_element(&values, i)?);
                Ok(env.get_string(&value)?.into())
            };
            Ok(Some(Installed {
                version: read(0)?,
                version_code: read(1)?.parse().unwrap_or_default(),
                signer: read(2)?,
            }))
        })
    }

    fn open_play_games(&self) -> Result<bool> {
        self.query(|env, reader| env.call_method(reader, "openPlayGames", "()Z", &[])?.z())
    }

    fn launch_installed(&self, version_code: i64, required_signer: &str) -> Result<LaunchOutcome> {
        let code = self.query(|env, reader| {
            let signer = env.new_string(required_signer)?;
            env.call_method(
                reader,
                "launchInstalled",
                "(JLjava/lang/String;)I",
                &[JValue::Long(version_code), JValue::Object(signer.as_ref())],
            )?
            .i()
        })?;
        Ok(match code {
            0 => LaunchOutcome::HandedOff,
            1 => LaunchOutcome::Missing,
            2 => LaunchOutcome::Changed,
            3 => LaunchOutcome::UnknownSigner,
            5 => LaunchOutcome::Denied,
            _ => LaunchOutcome::Unavailable,
        })
    }

    fn inspect(&self, path: &Path) -> Result<Option<Inspection>> {
        let path = path
            .to_str()
            .ok_or_else(|| anyhow!("invalid staged path"))?;
        self.query(|env, reader| {
            let input = env.new_string(path)?;
            let value = env
                .call_method(
                    reader,
                    "inspect",
                    "(Ljava/lang/String;)[Ljava/lang/String;",
                    &[JValue::Object(input.as_ref())],
                )?
                .l()?;
            if value.is_null() {
                return Ok(None);
            }
            let values = JObjectArray::from(value);
            let mut read = |i| -> jni::errors::Result<String> {
                let string = JString::from(env.get_object_array_element(&values, i)?);
                Ok(env.get_string(&string)?.into())
            };
            Ok(Some(Inspection {
                version: read(0)?,
                parts: read(1)?.parse().unwrap_or_default(),
                signer: read(2)?,
                version_code: read(3)?.parse().unwrap_or_default(),
            }))
        })
    }

    fn stage_installed(
        &self,
        destination: &Path,
        version_code: i64,
        required_signer: &str,
    ) -> Result<(String, u32)> {
        let path = destination
            .to_str()
            .ok_or_else(|| anyhow!("invalid installed archive path"))?;
        let (status, version, parts) = self.query(|env, reader| {
            let destination = env.new_string(path)?;
            let signer = env.new_string(required_signer)?;
            let value = env
                .call_method(
                    reader,
                    "stageInstalled",
                    "(Ljava/lang/String;JLjava/lang/String;)[Ljava/lang/String;",
                    &[
                        JValue::Object(destination.as_ref()),
                        JValue::Long(version_code),
                        JValue::Object(signer.as_ref()),
                    ],
                )?
                .l()?;
            let values = JObjectArray::from(value);
            let count = env.get_array_length(&values)?;
            let mut read = |index| -> jni::errors::Result<String> {
                let string = JString::from(env.get_object_array_element(&values, index)?);
                Ok(env.get_string(&string)?.into())
            };
            let status = read(0)?;
            if count == 3 && status == "ok" {
                Ok((status, read(1)?, read(2)?))
            } else {
                Ok((status, String::new(), String::new()))
            }
        })?;
        match status.as_str() {
            "ok" => Ok((version, parts.parse()?)),
            "changed" => Err(anyhow!(
                "installed Minecraft changed during archive; refresh and retry"
            )),
            "missing" => Err(anyhow!("Minecraft is no longer installed")),
            "denied" => Err(anyhow!("Android denied access to the installed APK files")),
            "signer" => Err(anyhow!("unknown installed Minecraft signing certificate")),
            _ => Err(anyhow!(
                "unable to read the installed Minecraft package set"
            )),
        }
    }
}
