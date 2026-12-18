use super::*;
use tokio::time::advance;

fn channel() -> (Out, mpsc::Receiver<(Message, OwnedSemaphorePermit)>) {
    let (tx, rx) = mpsc::channel(32);
    let (close, _) = watch::channel(false);
    (
        Out {
            tx,
            close,
            bytes: Arc::new(Semaphore::new(65536)),
        },
        rx,
    )
}
fn ticket(
    h: &mut Hub,
    id: &str,
    rx: &mut mpsc::Receiver<(Message, OwnedSemaphorePermit)>,
) -> (String, String) {
    h.data(
        id,
        Message::Text(json!({"signal":"ticket"}).to_string().into()),
        true,
        None,
    )
    .unwrap();
    loop {
        let (msg, _) = rx.try_recv().unwrap();
        let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if v["signal"] == "grant" {
            return (
                v["clientId"].as_str().unwrap().into(),
                v["ticket"].as_str().unwrap().into(),
            );
        }
    }
}
#[tokio::test(start_paused = true)]
async fn expiry_origin_rotation_and_lease() {
    let mut h = Hub::default();
    let (tx, mut rx) = channel();
    let origin = Some("https://viewer.invalid".to_string());
    let id = h
        .join("room", true, origin.clone(), tx, true, 8, None)
        .unwrap();
    let (link, _sink) = channel();
    let (client, pass) = ticket(&mut h, &id, &mut rx);
    advance(Duration::from_secs(20)).await;
    assert!(
        h.login(&client, pass.as_bytes(), &origin, link.clone())
            .is_none()
    );
    h.sweep();
    assert!(h.grants.is_empty());
    let (client, pass) = ticket(&mut h, &id, &mut rx);
    assert!(
        h.login(&client, pass.as_bytes(), &None, link.clone())
            .is_none()
    );
    let (_, up) = h
        .login(&client, pass.as_bytes(), &origin, link.clone())
        .unwrap();
    assert!(
        h.login(&client, pass.as_bytes(), &origin, link.clone())
            .is_none()
    );
    let down = up.strip_suffix("up").unwrap().to_string() + "down";
    let mut sub = vec![0, 1, 0, down.len() as u8];
    sub.extend(down.as_bytes());
    sub.push(0);
    h.packet(&id, &client, &up, 130, &sub).unwrap();
    advance(Duration::from_secs(20)).await;
    h.packet(&id, &client, &up, 192, &[]).unwrap();
    advance(Duration::from_millis(59999)).await;
    h.sweep();
    assert!(h.people[&id].online());
    advance(Duration::from_millis(1)).await;
    h.sweep();
    assert!(!h.people[&id].online());
    assert!(h.people[&id].mq.is_none());
    let (new, pass) = ticket(&mut h, &id, &mut rx);
    h.login(&new, pass.as_bytes(), &origin, link).unwrap();
    h.detach(&id, &client);
    assert_eq!(h.people[&id].mq.as_ref().unwrap().client, new);
    assert!(h.packet(&id, &client, &up, 192, &[]).is_none());
}
#[test]
fn replacing_room_revokes_all_grants_and_stale_closes_do_not_touch_successor() {
    let mut h = Hub::default();
    let (tx, mut rx) = channel();
    let host = h
        .join("room", true, None, tx.clone(), true, 8, None)
        .unwrap();
    let scope = h.rooms["room"].scope.clone();
    let guest = h
        .join("room", false, None, tx.clone(), true, 8, None)
        .unwrap();
    ticket(&mut h, &host, &mut rx);
    h.leave(&host);
    assert!(h.grants.is_empty() && h.people.is_empty());
    let replacement = h.join("room", true, None, tx, true, 8, None).unwrap();
    h.leave(&guest);
    h.leave(&host);
    assert_eq!(h.rooms["room"].host, replacement);
    assert_ne!(h.rooms["room"].scope, scope);
}
#[test]
fn framing_handles_partial_and_coalesced_packets_and_bounds_length() {
    assert_eq!(mqtt::take(&[48, 128]).unwrap(), None);
    assert_eq!(mqtt::take(&[192, 0, 224, 0]).unwrap(), Some((2, &[][..])));
    assert!(mqtt::take(&[48, 255, 255, 255]).is_err());
    assert!(mqtt::subscribe(&[0, 1, 0, 1, b'#', 0], "device/down").is_none());
    assert!(mqtt::subscribe(&[0, 0, 0, 1, b'a', 0], "a").is_none());
}

#[test]
fn metered_share_requires_approval_and_uses_host_bucket() {
    let mut h = Hub::default();
    let (tx, mut rx) = channel();
    let a = h
        .join("x", true, None, tx.clone(), true, 32, Some("owner".into()))
        .unwrap();
    let b = h
        .join("x", false, None, tx.clone(), true, 32, Some("other".into()))
        .unwrap();
    let issue = |subject: &str| {
        assert_eq!(subject, "owner");
        Some(json!({"sample":true}))
    };
    let request = || Message::Text(json!({"signal":"turn"}).to_string().into());
    h.data(&b, request(), true, Some(&|_| panic!("unauthorized grant")));
    h.data(
        &a,
        Message::Text(json!({"signal":"allow","peer":b}).to_string().into()),
        true,
        None,
    );
    h.data(&b, request(), true, Some(&issue));
    h.data(&b, request(), true, Some(&|_| panic!("rate limit")));
    let mut grants = 0;
    while let Ok((m, _)) = rx.try_recv() {
        if m.to_text().unwrap().contains("turn-grant") {
            grants += 1;
        }
    }
    assert_eq!(grants, 2);
    for i in 1..=5 {
        assert_eq!(
            h.join(
                &i.to_string(),
                true,
                None,
                tx.clone(),
                true,
                32,
                Some("owner".into())
            )
            .is_some(),
            i < 5
        );
    }
}
