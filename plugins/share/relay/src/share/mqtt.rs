//! Clean MQTT 3.1.1 sessions with one exact topic in each direction.
use axum::extract::ws::Message;
use serde_json::Value;

fn field<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = u16::from_be_bytes(bytes.split_off(..2)?.try_into().ok()?) as usize;
    bytes.split_off(..length)
}
pub fn connect(mut b: &[u8]) -> Option<(&str, &[u8])> {
    if field(&mut b)? != b"MQTT" || b.split_off(..4)? != [4, 194, 0, 40] {
        return None;
    }
    let id = std::str::from_utf8(field(&mut b)?).ok()?;
    if id.len() != 22 || field(&mut b)? != b"i-share" {
        return None;
    }
    let password = field(&mut b)?;
    (password.len() == 43 && b.is_empty()).then_some((id, password))
}
pub fn subscribe(mut b: &[u8], topic: &str) -> Option<Message> {
    let [hi, lo] = *b.first_chunk::<2>()?;
    b = &b[2..];
    if hi | lo == 0 || field(&mut b)? != topic.as_bytes() || b != [0] {
        return None;
    }
    Some(Message::Binary(vec![144, 3, hi, lo, 0].into()))
}
pub fn publish(mut b: &[u8], topic: &str) -> Option<Value> {
    if field(&mut b)? != topic.as_bytes() {
        return None;
    }
    serde_json::from_slice(b).ok()
}
pub fn down(topic: &str, msg: &Value) -> Message {
    let body = msg.to_string();
    let mut n = body.len() + topic.len() + 2;
    let mut bytes = vec![48];
    while n >= 128 {
        bytes.push((n as u8 & 127) | 128);
        n >>= 7;
    }
    bytes.push(n as u8);
    bytes.extend((topic.len() as u16).to_be_bytes());
    bytes.extend(topic.as_bytes());
    bytes.extend(body.as_bytes());
    Message::Binary(bytes.into())
}
// A WebSocket message may contain multiple MQTT packets or part of one.
pub fn take(bytes: &[u8]) -> Result<Option<(usize, &[u8])>, ()> {
    let mut n = 0;
    for i in 1..=3 {
        let Some(b) = bytes.get(i) else {
            return Ok(None);
        };
        n |= usize::from(b & 127) << ((i - 1) * 7);
        if n > 65000 {
            return Err(());
        }
        if b & 128 == 0 {
            let end = i + 1 + n;
            return Ok(bytes.get(i + 1..end).map(|body| (end, body)));
        }
    }
    Err(())
}
