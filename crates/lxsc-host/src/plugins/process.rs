use std::{
    io,
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};

use lxsc_proto::{Manifest, PROTOCOL_VERSION, env};
use nix::{
    errno::Errno,
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};
use serde_json::Value;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader},
    process::{Child, ChildStdin, Command},
    task::JoinHandle,
    time::timeout,
};

use super::{client::Connection, supervisor::PluginEndpoint};

pub(super) struct Process {
    child: Child,
    group: Pid,
    stdin: Option<ChildStdin>,
    logs: Vec<JoinHandle<()>>,
}

impl Process {
    pub(super) fn launch(
        executable: &Path,
        directory: &Path,
        manifest: &Manifest,
        endpoint: &PluginEndpoint,
        host_socket: &Path,
        log_level: &str,
    ) -> io::Result<Self> {
        let mut child = Command::new(executable)
            .current_dir(directory)
            .env_clear()
            .env(env::PLUGIN_ID, &manifest.id)
            .env(env::PLUGIN_SOCKET, &endpoint.socket)
            .env(env::HOST_SOCKET, host_socket)
            .env(env::PLUGIN_TOKEN, &endpoint.token)
            .env(env::PROTOCOL, PROTOCOL_VERSION.to_string())
            .env(env::LOG_LEVEL, log_level)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Tokio 直接提供安全的进程组接口，不使用 pre_exec 或任何 unsafe。
            .process_group(0)
            .kill_on_drop(true)
            .spawn()?;
        let group = Pid::from_raw(child.id().expect("新启动进程应有 PID") as i32);
        let stdin = child.stdin.take();
        let logs = vec![
            tokio::spawn(forward_logs(
                child.stdout.take().expect("已设置标准输出管道"),
                manifest.id.clone(),
                "stdout",
            )),
            tokio::spawn(forward_logs(
                child.stderr.take().expect("已设置标准错误管道"),
                manifest.id.clone(),
                "stderr",
            )),
        ];
        Ok(Self {
            child,
            group,
            stdin,
            logs,
        })
    }

    pub(super) fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }

    fn signal(&self, signal: Signal, id: &str) {
        let result = killpg(self.group, signal).or_else(|_| {
            self.child.id().map_or(Err(Errno::ESRCH), |pid| {
                kill(Pid::from_raw(pid as i32), signal)
            })
        });
        if let Err(error) = result
            && error != Errno::ESRCH
        {
            tracing::warn!(plugin = id, %error, ?signal, "终止插件进程组失败");
        }
    }

    pub(super) async fn stop(mut self, connection: &Connection, id: &str) {
        let graceful = async {
            tokio::select! {
                status = self.child.wait() => status,
                result = connection.shutdown() => {
                    // 控制面已失败就立即升级信号，不空等剩余的优雅停机窗口。
                    result.map_err(io::Error::other)?;
                    self.child.wait().await
                },
            }
        };
        if !matches!(timeout(Duration::from_secs(3), graceful).await, Ok(Ok(_))) {
            drop(self.stdin.take());
            self.signal(Signal::SIGTERM, id);
            if !matches!(
                timeout(Duration::from_secs(2), self.child.wait()).await,
                Ok(Ok(_))
            ) {
                self.signal(Signal::SIGKILL, id);
                if let Err(error) = self.child.kill().await {
                    tracing::warn!(plugin = id, %error, "发送 SIGKILL 或回收插件失败");
                }
            }
        }
        drop(self.stdin.take());
        // 组长即使先退出，仍需终止继承日志管道或忽略 SIGTERM 的孙进程。
        self.signal(Signal::SIGKILL, id);
        for mut log in self.logs.drain(..) {
            if timeout(Duration::from_millis(100), &mut log).await.is_err() {
                log.abort();
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // 监管任务取消/异常退出同样不能留下插件派生的进程。
        let _ = killpg(self.group, Signal::SIGKILL);
        for log in &self.logs {
            log.abort();
        }
    }
}

const MAX_LOG_LINE_BYTES: usize = 64 * 1024;

async fn read_log_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> io::Result<Option<bool>> {
    line.clear();
    let mut seen = false;
    let mut truncated = false;
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            return Ok(seen.then_some(truncated));
        }
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let length = newline.unwrap_or(buffer.len());
        let kept = length.min(MAX_LOG_LINE_BYTES - line.len());
        line.extend_from_slice(&buffer[..kept]);
        truncated |= kept < length;
        seen = true;
        reader.consume(length + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Some(truncated));
        }
    }
}

async fn forward_logs(pipe: impl AsyncRead + Unpin, plugin: String, stream: &'static str) {
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    while let Ok(Some(truncated)) = read_log_line(&mut reader, &mut line).await {
        let bytes = line.strip_suffix(b"\r").unwrap_or(&line);
        let text = String::from_utf8_lossy(bytes);
        if !truncated
            && let Ok(Value::Object(mut fields)) = serde_json::from_slice(bytes)
            && let (Some(Value::String(level)), Some(Value::String(message))) =
                (fields.remove("level"), fields.remove("msg"))
        {
            let fields = Value::Object(fields);
            match level.as_str() {
                "error" => tracing::error!(%plugin, stream, %fields, "{message}"),
                "warn" => tracing::warn!(%plugin, stream, %fields, "{message}"),
                "debug" => tracing::debug!(%plugin, stream, %fields, "{message}"),
                _ => tracing::info!(%plugin, stream, %fields, "{message}"),
            }
        } else {
            tracing::info!(%plugin, stream, truncated, "{text}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    use tokio::time::sleep;

    fn script(content: &str) -> (tempfile::TempDir, Process, Connection) {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let executable = directory.path().join("plugin");
        fs::write(&executable, format!("#!/bin/sh\n{content}\n")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let manifest: Manifest = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/source/plugin.json"
        ))
        .unwrap();
        let endpoint = PluginEndpoint::new(
            directory.path().join("不存在的控制面.sock"),
            "process-test-token".into(),
        )
        .unwrap();
        let connection = endpoint.connection.clone();
        let process = Process::launch(
            &executable,
            directory.path(),
            &manifest,
            &endpoint,
            &directory.path().join("host.sock"),
            "info",
        )
        .unwrap();
        (directory, process, connection)
    }

    async fn descendant(directory: &Path) -> Pid {
        timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(raw) = fs::read_to_string(directory.join("child.pid"))
                    && let Ok(pid) = raw.trim().parse::<i32>()
                {
                    return Pid::from_raw(pid);
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("测试插件未派生孙进程")
    }

    #[cfg(target_os = "linux")]
    async fn terminated(pid: Pid) {
        timeout(Duration::from_secs(1), async {
            loop {
                let running = fs::read_to_string(format!("/proc/{pid}/stat"))
                    .ok()
                    .and_then(|raw| raw.rsplit_once(") ").map(|(_, rest)| rest.starts_with('Z')))
                    .is_some_and(|zombie| !zombie);
                if !running {
                    break;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("孙进程没有随插件及时终止");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn 整组_sigterm_回收孙进程且控制面失败不空等() {
        let (directory, process, connection) = script(
            "trap 'wait; exit 0' TERM\n/bin/sleep 30 &\nprintf '%s' \"$!\" > child.pid\nwait",
        );
        let parent = process.group;
        let child = descendant(directory.path()).await;
        assert_eq!(nix::unistd::getpgid(Some(parent)).unwrap(), parent);
        assert_eq!(nix::unistd::getpgid(Some(child)).unwrap(), parent);
        timeout(
            Duration::from_secs(2),
            process.stop(&connection, "测试插件"),
        )
        .await
        .expect("控制面失败不应等待三秒优雅窗口");
        assert_eq!(kill(parent, None), Err(Errno::ESRCH));
        terminated(child).await;
        assert_eq!(
            kill(child, None),
            Err(Errno::ESRCH),
            "shell 应完成孙进程回收"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn 整组_sigkill_终止忽略_sigterm_的插件及孙进程() {
        let (directory, process, connection) =
            script("trap '' TERM\n/bin/sleep 30 &\nprintf '%s' \"$!\" > child.pid\nwait");
        let parent = process.group;
        let child = descendant(directory.path()).await;
        timeout(
            Duration::from_secs(4),
            process.stop(&connection, "测试插件"),
        )
        .await
        .expect("强停必须及时结束");
        assert_eq!(kill(parent, None), Err(Errno::ESRCH));
        terminated(child).await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn 监管任务释放进程对象也会终止整个进程组() {
        let (directory, process, _connection) =
            script("trap '' TERM\n/bin/sleep 30 &\nprintf '%s' \"$!\" > child.pid\nwait");
        let child = descendant(directory.path()).await;
        drop(process);
        terminated(child).await;
    }

    #[tokio::test]
    async fn 超长日志只保留六十四k并丢弃同一行剩余字节() {
        let mut bytes = vec![b'x'; MAX_LOG_LINE_BYTES * 10];
        bytes.extend_from_slice("\n下一行\r\n\n".as_bytes());
        let mut reader = BufReader::new(bytes.as_slice());
        let mut line = Vec::new();
        assert_eq!(
            read_log_line(&mut reader, &mut line).await.unwrap(),
            Some(true)
        );
        assert_eq!(line, vec![b'x'; MAX_LOG_LINE_BYTES]);
        assert!(line.capacity() <= MAX_LOG_LINE_BYTES);
        assert_eq!(
            read_log_line(&mut reader, &mut line).await.unwrap(),
            Some(false)
        );
        assert_eq!(line, "下一行\r".as_bytes());
        assert_eq!(
            read_log_line(&mut reader, &mut line).await.unwrap(),
            Some(false)
        );
        assert!(line.is_empty());
        assert_eq!(read_log_line(&mut reader, &mut line).await.unwrap(), None);
    }

    #[tokio::test]
    async fn 无换行日志到eof也不会无限扩张行缓冲() {
        let bytes = vec![b'x'; MAX_LOG_LINE_BYTES * 10];
        let mut reader = BufReader::new(bytes.as_slice());
        let mut line = Vec::new();
        assert_eq!(
            read_log_line(&mut reader, &mut line).await.unwrap(),
            Some(true)
        );
        assert_eq!(line.len(), MAX_LOG_LINE_BYTES);
        assert!(line.capacity() <= MAX_LOG_LINE_BYTES);
        assert_eq!(read_log_line(&mut reader, &mut line).await.unwrap(), None);
        let mut reader = BufReader::new("正常末行".as_bytes());
        assert_eq!(
            read_log_line(&mut reader, &mut line).await.unwrap(),
            Some(false)
        );
        assert_eq!(line, "正常末行".as_bytes());
    }
}
