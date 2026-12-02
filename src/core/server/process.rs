//! 服务端进程：启动、发送命令、停止。
//!
//! 标准输出和标准错误都按行回调，图形界面据此刷新控制台，命令行直接打印。

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::thread;

use super::{ServerDef, ServerError};
use crate::core::logging;

/// 已启动的服务端进程。
pub struct ServerHandle {
    pub dir: PathBuf,
    child: Child,
    stdin: Option<ChildStdin>,
}

impl ServerHandle {
    /// 启动服务端；`on_line` 会在独立的读取线程中被调用。
    pub fn start(
        def: &ServerDef,
        on_line: impl Fn(String) + Send + Sync + 'static,
    ) -> Result<Self, ServerError> {
        if !def.installed() {
            return Err(ServerError::Installer(format!(
                "the server in {} has not been installed",
                def.dir.display()
            )));
        }
        let java = def.java_executable();
        logging::info(&format!(
            "server starting: name='{}', version={}, loader={}, port={}, java={}, memory={}, dir={}",
            def.name,
            def.minecraft_version,
            def.loader.label(),
            def.port,
            java.display(),
            def.memory_mb,
            def.dir.display()
        ));
        let mut command = build_command(def, &java);
        apply_java_env(&mut command, &java);
        let mut child = command
            .current_dir(&def.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        logging::info(&format!(
            "server process started: pid={}, dir={}",
            child.id(),
            def.dir.display()
        ));
        let stdin = child.stdin.take();
        let on_line = Arc::new(on_line);
        if let Some(stdout) = child.stdout.take() {
            spawn_reader(stdout, on_line.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_reader(stderr, on_line);
        }
        Ok(Self {
            dir: def.dir.clone(),
            child,
            stdin,
        })
    }

    /// 向服务端控制台写入一行命令。
    pub fn send(&mut self, line: &str) -> Result<(), ServerError> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(ServerError::NotRunning);
        };
        stdin.write_all(line.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()?;
        Ok(())
    }

    /// 发送 `stop`，让服务端保存存档后正常退出。
    pub fn stop(&mut self) -> Result<(), ServerError> {
        logging::info("server stop requested");
        self.send("stop")
    }

    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>, ServerError> {
        let status = self.child.try_wait()?;
        if let Some(status) = &status {
            logging::info(&format!("server process exited with {status}"));
        }
        Ok(status)
    }

    pub fn kill(&mut self) -> Result<(), ServerError> {
        self.child.kill()?;
        logging::info("server process killed");
        Ok(())
    }

    pub fn dir(&self) -> &PathBuf {
        &self.dir
    }
}

fn build_command(def: &ServerDef, java: &std::path::Path) -> Command {
    if let Some(jar) = def.server_jar() {
        let mut command = Command::new(java);
        if def.memory_mb > 0 {
            command.arg(format!("-Xmx{}M", def.memory_mb));
        }
        command.arg("-jar").arg(jar).arg("nogui");
        return command;
    }
    // Forge/NeoForge 由安装器生成 run.bat / run.sh，内存写在 user_jvm_args.txt。
    #[cfg(windows)]
    {
        let mut command = Command::new("cmd");
        command.arg("/C").arg("run.bat").arg("nogui");
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new("sh");
        command.arg("run.sh").arg("nogui");
        command
    }
}

/// 让启动脚本里的 `java` 解析到用户配置的 Java。
fn apply_java_env(command: &mut Command, java: &std::path::Path) {
    let Some(parent) = java.parent() else {
        return;
    };
    if parent.as_os_str().is_empty() {
        return;
    }
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![parent.to_path_buf()];
    paths.extend(std::env::split_paths(&current));
    match std::env::join_paths(paths) {
        Ok(joined) => {
            command.env("PATH", joined);
        }
        Err(error) => {
            // PATH 拼接失败时保持原环境，服务端仍可能通过启动脚本里的 java 启动。
            logging::error(
                "server",
                &format!("failed to prepend java directory to PATH: {error}"),
            );
        }
    }
}

fn spawn_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    on_line: Arc<dyn Fn(String) + Send + Sync>,
) {
    thread::spawn(move || {
        let reader = BufReader::new(reader);
        for line in reader.lines().map_while(Result::ok) {
            on_line(line);
        }
    });
}
