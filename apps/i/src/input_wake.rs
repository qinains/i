use std::time::Duration;

/// Subscribe before checking the inbox. A datagram only means "read again";
/// the durable inbox is authoritative even if notification delivery fails.
pub(crate) struct InputWake {
    #[cfg(unix)]
    socket: Option<tokio::net::UnixDatagram>,
}

impl InputWake {
    pub(crate) fn listen() -> Self {
        Self {
            #[cfg(unix)]
            socket: std::env::var(i_session::steering::TURN_ENV)
                .ok()
                .as_deref()
                .and_then(Self::bind),
        }
    }

    #[cfg(unix)]
    fn bind(turn: &str) -> Option<tokio::net::UnixDatagram> {
        tokio::net::UnixDatagram::bind(i_session::steering::wake_path(turn)?).ok()
    }

    pub(crate) async fn changed(&self) {
        #[cfg(unix)]
        if let Some(socket) = &self.socket {
            let mut byte = [0];
            match tokio::time::timeout(Duration::from_secs(3), socket.recv(&mut byte)).await {
                Err(_) | Ok(Ok(_)) => return,
                Ok(Err(_)) => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

#[cfg(unix)]
impl Drop for InputWake {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket
            && let Ok(address) = socket.local_addr()
            && let Some(path) = address.as_pathname()
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn committed_input_wakes_only_its_turn_even_before_recv() -> anyhow::Result<()> {
    use i_session::steering;
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    let turn = steering::begin_turn(&inbox, false, None)?;
    let wake = InputWake {
        socket: Some(InputWake::bind(&turn).unwrap()),
    };
    let other = dir.path().join("other.json");
    steering::begin_turn(&other, false, None)?;
    steering::enqueue_local(&other, "different task")?;
    assert!(steering::enqueue_local(&inbox, "").is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(40), wake.changed())
            .await
            .is_err()
    );
    steering::enqueue_local(&inbox, "new direction")?;
    tokio::time::timeout(Duration::from_millis(500), wake.changed()).await?;
    assert!(steering::has_pending(&inbox)?);
    drop(wake);
    assert!(!steering::wake_path(&turn).unwrap().exists());
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn unavailable_notification_channel_still_rechecks_without_spinning() {
    let wake = InputWake {
        #[cfg(unix)]
        socket: None,
    };
    let start = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(2), wake.changed())
        .await
        .unwrap();
    assert!(start.elapsed() >= Duration::from_millis(250));
}
