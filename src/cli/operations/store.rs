//! Hand off the retail product to its OS provider. No launcher account/session is read.
use super::*;
use anyhow::ensure;
const PRODUCT: &str = "9NBLGGH2JHXJ";
const APP: &str = "Microsoft.MinecraftUWP_8wekyb3d8bbwe!App";
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub(crate) enum Command {
    /// 查看零售版商品元数据。首次使用 msstore 应先在终端接受其条款。
    Show {
        #[arg(long)]
        dry_run: bool,
    },
    /// 用 WinGet 下载官方离线包（可能要求组织许可证权限）；不会自动同意条款。
    Download {
        #[arg(long)]
        directory: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// 用 WinGet 安装已拥有的商店版本；不购买、不登录。
    Install {
        #[arg(long)]
        dry_run: bool,
    },
    /// 通过 Windows 应用激活接口启动已注册的零售版。
    Launch {
        #[arg(long)]
        dry_run: bool,
    },
}
pub(super) async fn run(cmd: Command) -> Result<Value> {
    let (verb, dir, dry) = match cmd {
        Command::Show { dry_run } => ("show", None, dry_run),
        Command::Download { directory, dry_run } => ("download", Some(directory), dry_run),
        Command::Install { dry_run } => ("install", None, dry_run),
        Command::Launch { dry_run } => {
            if dry_run {
                return Ok(json!({"dryRun":true,"provider":"windows-app-activation","appId":APP}));
            }
            #[cfg(windows)]
            {
                let pid =
                    crate::core::minecraft::launcher::start::launch_uwp_command_only(APP, None)
                        .await?;
                return Ok(json!({"provider":"windows-app-activation","appId":APP,"pid":pid}));
            }
            #[cfg(not(windows))]
            bail!("本命令只支持 Windows")
        }
    };
    let mut args: Vec<String> = [
        verb,
        "--id",
        PRODUCT,
        "--exact",
        "--source",
        "msstore",
        "--disable-interactivity",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    if let Some(dir) = dir {
        ensure!(!dir.as_os_str().is_empty(), "下载目录不得为空");
        if dir.try_exists()? {
            ensure!(
                dir.is_dir() && std::fs::read_dir(&dir)?.next().is_none(),
                "请选择新的或空的目录"
            );
        }
        args.extend([
            "--download-directory".to_owned(),
            dir.to_str()
                .ok_or_else(|| anyhow!("目录不是有效的 Unicode"))?
                .to_owned(),
        ]);
    }
    if verb != "show" {
        args.extend(["--authentication-mode".to_owned(), "silent".into()]);
    }
    if dry {
        return Ok(json!({"dryRun":true,"provider":"winget","args":args}));
    }
    #[cfg(windows)]
    {
        let path = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("找不到 Windows App Installer"))?
            .join("Microsoft/WindowsApps/winget.exe");
        let output = std::process::Command::new(path)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| anyhow!("无法启动 WinGet：{e}"))?;
        let code = output.status.code();
        let msg = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        ensure!(
            output.status.success(),
            "WinGet {verb} 失败（退出码 {code:?}）。请检查商店服务、已接受的条款、帐户授权以及 WinGet 版本；不会自动接受条款或变更许可。"
        );
        Ok(
            json!({"provider":"winget","product":PRODUCT,"operation":verb,"exitCode":code,"message":msg}),
        )
    }
    #[cfg(not(windows))]
    bail!("本命令只支持 Windows")
}
