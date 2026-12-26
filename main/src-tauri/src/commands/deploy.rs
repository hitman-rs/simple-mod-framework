use std::{
	io::{BufRead, BufReader},
	process::Command,
	sync::Mutex
};

use color_eyre::eyre::{OptionExt, Result, eyre};
use ipc_channel::{
	IpcError, TryRecvError,
	ipc::{IpcOneShotServer, IpcSender}
};
use serde::{Deserialize, Serialize};
use simple_mod_framework::run::{DeployIncomingMessage, DeployMessage};
use specta::Type;
use tauri::{AppHandle, Manager, async_runtime};
use tauri_specta::Event;
use tryvial::{try_block, try_fn};

#[derive(Serialize, Deserialize, Debug, Clone, Type, Event)]
pub struct DeployIPCMessages(Vec<DeployMessage>);

#[derive(Serialize, Deserialize, Debug, Clone, Type, Event)]
pub struct DeployError(String);

#[derive(Serialize, Deserialize, Debug, Clone, Type, Event)]
pub struct DeployOutput(String);

#[derive(Serialize, Deserialize, Debug, Clone, Type, Event)]
pub struct DeployExitCode(i32);

pub(crate) fn no_window(command: &mut Command) -> &mut Command {
	#[cfg(windows)]
	{
		use std::os::windows::process::CommandExt;
		command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
	}
	#[cfg(not(windows))]
	{
		command
	}
}

pub(crate) struct DeployIPCSender {
	pub(crate) tx: Mutex<Option<ipc_channel::ipc::IpcSender<Vec<u8>>>>
}

#[try_fn]
#[tauri::command]
#[specta::specta]
pub fn rs_deploy(app: AppHandle) -> Result<(), String> {
	app.manage(DeployIPCSender { tx: None.into() });

	let (ipc, ipc_name) = IpcOneShotServer::<Vec<u8>>::new().map_err(|x| format!("{x:?}"))?;

	let reader = duct::cmd!(
		std::env::current_exe().map_err(|x| format!("{x:?}"))?,
		"deploy",
		"--non-interactive",
		"--ipc",
		ipc_name
	)
	.before_spawn(|cmd| {
		no_window(cmd);
		Ok(())
	})
	.stderr_to_stdout()
	.unchecked()
	.reader()
	.map_err(|x| format!("{x:?}"))?;

	async_runtime::spawn_blocking({
		let app = app.clone();
		move || {
			let x: Result<_> = try_block! {
				let (rx, msg) = ipc.accept()?;

				let msg = serde_brief::from_slice(&msg)?;
				if let DeployMessage::ReverseIpc { name } = &msg {
					let sender = IpcSender::connect(name.to_owned())?;
					sender.send(serde_brief::to_vec(&DeployIncomingMessage::Hello)?)?;
					app.state::<DeployIPCSender>().tx.lock().unwrap().replace(sender);
				}
				DeployIPCMessages(vec![msg]).emit(&app)?;

				let mut received: Vec<DeployMessage> = vec![];
				let mut last_emit = std::time::Instant::now();
				loop {
					match rx.try_recv_timeout(std::time::Duration::from_millis(10)) {
						Ok(msg) => {
							let msg = serde_brief::from_slice(&msg)?;
							if let DeployMessage::ReverseIpc { name } = &msg {
								let sender = IpcSender::connect(name.to_owned())?;
								sender.send(serde_brief::to_vec(&DeployIncomingMessage::Hello)?)?;
								app.state::<DeployIPCSender>().tx.lock().unwrap().replace(sender);
							}
							received.push(msg);

							if last_emit.elapsed() > std::time::Duration::from_millis(20) {
								DeployIPCMessages(std::mem::take(&mut received)).emit(&app)?;
								last_emit = std::time::Instant::now();
							}
						}

						Err(TryRecvError::Empty) => {
							if !received.is_empty() && last_emit.elapsed() > std::time::Duration::from_millis(20) {
								DeployIPCMessages(std::mem::take(&mut received)).emit(&app)?;
								last_emit = std::time::Instant::now();
							}
						}

						Err(TryRecvError::IpcError(IpcError::Disconnected)) => {
							DeployIPCMessages(std::mem::take(&mut received)).emit(&app)?;
							break
						},

						Err(TryRecvError::IpcError(e)) => Err(eyre!("IPC error: {e:?}"))?
					}
				}
			};

			app.state::<DeployIPCSender>().tx.lock().unwrap().take();

			if let Err(e) = x
				&& e.downcast_ref::<IpcError>()
					.is_none_or(|x| !matches!(x, IpcError::Disconnected))
			{
				DeployError(format!("{e:?}")).emit(&app).unwrap();
			}
		}
	});

	async_runtime::spawn_blocking(move || {
		let x: Result<_> = try_block! {
			for line in BufReader::new(&reader).lines() {
				DeployOutput(line?).emit(&app)?;
			}

			DeployExitCode(
				reader
					.try_wait()?
					.ok_or_eyre("No output")?
					.status
					.code()
					.unwrap_or(-100)
			)
			.emit(&app)?;
		};

		app.state::<DeployIPCSender>().tx.lock().unwrap().take();

		if let Err(e) = x {
			DeployError(format!("{e:?}")).emit(&app).unwrap();
		}
	});
}

#[tauri::command]
#[specta::specta]
pub async fn rs_send_deploy_message(app: AppHandle, message: DeployIncomingMessage) -> Result<(), String> {
	app.state::<DeployIPCSender>()
		.tx
		.lock()
		.unwrap()
		.as_ref()
		.ok_or_else(|| "No IPC sender available".into())
		.and_then(|tx| {
			tx.send(serde_brief::to_vec(&message).map_err(|x| format!("{x:?}"))?)
				.map_err(|x| format!("{x:?}"))
		})
}
