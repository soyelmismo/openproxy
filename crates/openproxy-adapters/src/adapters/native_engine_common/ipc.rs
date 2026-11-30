use crate::adapters::CoreError;
#[cfg(test)]
use std::path::Path;
use std::{
    io::{Read, Write},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout},
};

pub(crate) fn ipc_internal(label: &str, e: impl std::fmt::Display) -> CoreError {
    CoreError::Internal(format!("{label} worker IPC: {e}"))
}

pub(crate) fn validate_ipc_length(
    len: usize,
    frame_limit: usize,
    invalid_msg: &str,
) -> Result<(), CoreError> {
    if len == 0 || len > frame_limit {
        return Err(CoreError::Validation(invalid_msg.into()));
    }
    Ok(())
}

pub(crate) fn encode_ipc_frame(
    value: &impl serde::Serialize,
    frame_limit: usize,
    label: &str,
    invalid_msg: &str,
) -> Result<Vec<u8>, CoreError> {
    let bytes = serde_json::to_vec(value).map_err(|e| ipc_internal(label, e))?;
    validate_ipc_length(bytes.len(), frame_limit, invalid_msg)?;
    Ok(bytes)
}

pub(crate) fn read_ipc_frame(
    reader: &mut impl Read,
    frame_limit: usize,
    label: &str,
    invalid_msg: &str,
) -> Result<Vec<u8>, CoreError> {
    let mut size = [0u8; 4];
    reader
        .read_exact(&mut size)
        .map_err(|e| ipc_internal(label, e))?;
    let len = u32::from_be_bytes(size) as usize;
    validate_ipc_length(len, frame_limit, invalid_msg)?;
    let mut bytes = vec![0; len];
    reader
        .read_exact(&mut bytes)
        .map_err(|e| ipc_internal(label, e))?;
    Ok(bytes)
}

pub(crate) fn write_ipc_frame(
    writer: &mut impl Write,
    value: &impl serde::Serialize,
    frame_limit: usize,
    label: &str,
    invalid_msg: &str,
) -> Result<(), CoreError> {
    let bytes = encode_ipc_frame(value, frame_limit, label, invalid_msg)?;
    writer
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .map_err(|e| ipc_internal(label, e))?;
    writer
        .write_all(&bytes)
        .map_err(|e| ipc_internal(label, e))?;
    writer.flush().map_err(|e| ipc_internal(label, e))
}

pub(crate) fn run_ipc_worker_loop<S, Req, Resp, InitFn, HandleFn, E>(
    frame_limit: usize,
    label: &str,
    invalid_msg: &str,
    init_fn: InitFn,
    handle_fn: HandleFn,
) -> Result<(), CoreError>
where
    S: serde::de::DeserializeOwned,
    Req: serde::de::DeserializeOwned,
    Resp: serde::Serialize,
    InitFn: FnOnce(&S) -> Result<E, CoreError>,
    HandleFn: Fn(&E, &Req) -> Result<Resp, CoreError>,
{
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let settings_bytes = read_ipc_frame(&mut input, frame_limit, label, invalid_msg)?;
    let settings: S =
        serde_json::from_slice(&settings_bytes).map_err(|e| ipc_internal(label, e))?;
    let engine = match init_fn(&settings) {
        Ok(engine) => engine,
        Err(error) => {
            write_ipc_frame(
                &mut output,
                &Result::<(), String>::Err(error.to_string()),
                frame_limit,
                label,
                invalid_msg,
            )?;
            return Err(error);
        }
    };
    write_ipc_frame(
        &mut output,
        &Result::<(), String>::Ok(()),
        frame_limit,
        label,
        invalid_msg,
    )?;
    loop {
        let Ok(frame) = read_ipc_frame(&mut input, frame_limit, label, invalid_msg) else {
            return Ok(());
        };
        let request: Req = serde_json::from_slice(&frame).map_err(|e| ipc_internal(label, e))?;
        let result = handle_fn(&engine, &request).map_err(|e| e.to_string());
        write_ipc_frame(&mut output, &result, frame_limit, label, invalid_msg)?;
    }
}

pub(crate) struct IpcWorkerClient {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
    frame_limit: usize,
    label: &'static str,
    invalid_msg: &'static str,
}

impl Drop for IpcWorkerClient {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

impl IpcWorkerClient {
    pub async fn stop(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }

    pub async fn start<S: serde::Serialize>(
        settings: &S,
        worker_arg: &str,
        env_whitelist: &[&str],
        startup_deadline: Duration,
        frame_limit: usize,
        label: &'static str,
        invalid_msg: &'static str,
    ) -> Result<Self, CoreError> {
        let executable = std::env::current_exe().map_err(|e| ipc_internal(label, e))?;
        #[cfg(test)]
        let executable = executable
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| ipc_internal(label, "missing test binary directory"))?
            .join("openproxy");
        let mut command = tokio::process::Command::new(executable);
        command
            .arg(worker_arg)
            .env_clear()
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        for &name in env_whitelist {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut child = command.spawn().map_err(|e| ipc_internal(label, e))?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| ipc_internal(label, "missing stdin"))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| ipc_internal(label, "missing stdout"))?;
        let mut client = Self {
            child,
            input,
            output,
            frame_limit,
            label,
            invalid_msg,
        };
        let ready: Result<(), String> = client.exchange(settings, startup_deadline).await?;
        ready.map_err(|e| ipc_internal(label, e))?;
        Ok(client)
    }

    pub async fn call<Req: serde::Serialize, Resp: serde::de::DeserializeOwned>(
        &mut self,
        request: &Req,
        deadline: Duration,
    ) -> Result<Resp, CoreError> {
        let response: Result<Resp, String> = self.exchange(request, deadline).await?;
        response.map_err(|e| ipc_internal(self.label, e))
    }

    pub async fn exchange<T: serde::de::DeserializeOwned>(
        &mut self,
        value: &impl serde::Serialize,
        deadline: Duration,
    ) -> Result<T, CoreError> {
        let bytes = encode_ipc_frame(value, self.frame_limit, self.label, self.invalid_msg)?;
        let label = self.label;
        let frame_limit = self.frame_limit;
        let invalid_msg = self.invalid_msg;
        tokio::time::timeout(deadline, async {
            self.input
                .write_u32(bytes.len() as u32)
                .await
                .map_err(|e| ipc_internal(label, e))?;
            self.input
                .write_all(&bytes)
                .await
                .map_err(|e| ipc_internal(label, e))?;
            self.input
                .flush()
                .await
                .map_err(|e| ipc_internal(label, e))?;
            let len = self
                .output
                .read_u32()
                .await
                .map_err(|e| ipc_internal(label, e))? as usize;
            validate_ipc_length(len, frame_limit, invalid_msg)?;
            let mut response = vec![0; len];
            self.output
                .read_exact(&mut response)
                .await
                .map_err(|e| ipc_internal(label, e))?;
            serde_json::from_slice(&response).map_err(|e| ipc_internal(label, e))
        })
        .await
        .map_err(|_| ipc_internal(label, "deadline exceeded"))?
    }
}

#[cfg(test)]
macro_rules! define_ipc_frame_tests {
    () => {
        #[test]
        fn frames_reject_oversize_truncation_and_zero() {
            for len in [0, FRAME_LIMIT + 1] {
                assert!(read_frame(&mut &(len as u32).to_be_bytes()[..]).is_err());
            }
            assert!(read_frame(&mut &[0, 0, 0, 2, b'{'][..]).is_err());
        }

        #[test]
        fn frames_roundtrip_unicode() {
            let mut bytes = Vec::new();
            write_frame(&mut bytes, &"¿日本語 🦀?").unwrap();
            let frame = read_frame(&mut bytes.as_slice()).unwrap();
            assert_eq!(
                serde_json::from_slice::<String>(&frame).unwrap(),
                "¿日本語 🦀?"
            );
        }
    };
}
#[cfg(test)]
pub(crate) use define_ipc_frame_tests;
