use super::*;
#[cfg(test)]
mod tests;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::time::Instant;

fn random<const N: usize>() -> String {
    let mut raw = [0; N];
    getrandom::fill(&mut raw).expect("OS random");
    URL_SAFE_NO_PAD.encode(raw)
}

struct Room {
    host: String,
    guests: Vec<String>,
    scope: String,
    owner: Option<String>,
}
struct Link {
    client: String,
    down: String,
    tx: Out,
    subscribed: bool,
}
struct Member {
    room: String,
    origin: Option<String>,
    tx: Out,
    approved: bool,
    mq: Option<Link>,
    online_until: Option<Instant>,
    ticket: Option<String>,
    next: Instant,
    turn_next: Instant,
}
struct Grant {
    peer: String,
    hash: [u8; 32],
    until: Instant,
}

#[derive(Default)]
pub struct Hub {
    rooms: HashMap<String, Room>,
    people: HashMap<String, Member>,
    grants: HashMap<String, Grant>,
}
fn sealed(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        (40..=58000).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
    })
}
fn seq(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| (1..=9007199254740991).contains(n))
}
impl Member {
    fn online(&self) -> bool {
        self.online_until
            .is_some_and(|until| until > Instant::now())
    }
    fn deliver(&self, v: Value) {
        if let Some(m) = &self.mq
            && m.subscribed
        {
            m.tx.send(mqtt::down(&m.down, &v));
        }
    }
}
impl Hub {
    pub fn join(
        &mut self,
        id: &str,
        host: bool,
        origin: Option<String>,
        tx: Out,
        enabled: bool,
        limit: usize,
        owner: Option<String>,
    ) -> Option<String> {
        let peer = uuid::Uuid::new_v4().to_string();
        if host {
            if owner.is_some() && self.rooms.values().filter(|r| r.owner == owner).count() >= 5 {
                return None;
            }
            if self.rooms.contains_key(id) || self.rooms.len() >= limit.div_ceil(2) {
                return None;
            }
            self.rooms.insert(
                id.into(),
                Room {
                    host: peer.clone(),
                    guests: vec![],
                    scope: random::<16>(),
                    owner,
                },
            );
        }
        let room = self.rooms.get_mut(id)?;
        if !host {
            if room.guests.len() >= if room.owner.is_some() { 4 } else { 8 } {
                return None;
            }
            room.guests.push(peer.clone());
            self.people.get(&room.host)?.tx.json(json!({"open":peer}));
        }
        let mut ready = json!({"ready":peer});
        if host {
            ready["peerClose"] = json!(true);
            ready["binary"] = json!(true);
        }
        if enabled {
            ready["mqtt"] = json!(true);
        }
        tx.json(ready);
        self.people.insert(
            peer.clone(),
            Member {
                room: id.into(),
                origin,
                tx,
                approved: host,
                mq: None,
                online_until: None,
                ticket: None,
                next: Instant::now(),
                turn_next: Instant::now(),
            },
        );
        Some(peer)
    }
    fn remove(&mut self, id: &str) {
        if let Some(m) = self.people.remove(id) {
            if let Some(key) = m.ticket {
                self.grants.remove(&key);
            }
            m.tx.stop();
            if let Some(mq) = m.mq {
                mq.tx.stop();
            }
        }
    }
    pub fn leave(&mut self, id: &str) {
        let Some(m) = self.people.get(id) else { return };
        let key = m.room.clone();
        let room = self.rooms.get_mut(&key).unwrap();
        if room.host == id {
            let room = self.rooms.remove(&key).unwrap();
            for guest in room.guests {
                self.remove(&guest);
            }
        } else {
            room.guests.retain(|g| g != id);
            let host = room.host.clone();
            self.people[&host].tx.json(json!({"close":id}));
            self.snapshot(&host);
        }
        self.remove(id);
    }
    fn partner(&self, id: &str, peer: &str) -> Option<&Member> {
        let room = self.rooms.get(&self.people.get(id)?.room)?;
        if room.host == id {
            if !room.guests.iter().any(|p| p == peer) {
                return None;
            }
            self.people.get(peer)
        } else if peer == id {
            self.people.get(&room.host)
        } else {
            None
        }
    }
    fn snapshot(&self, id: &str) {
        let m = &self.people[id];
        let r = &self.rooms[&m.room];
        let peers: Vec<&str> = if id == r.host {
            r.guests
                .iter()
                .filter(|p| self.people[*p].approved && self.people[*p].online())
                .map(String::as_str)
                .collect()
        } else if m.approved && self.people[&r.host].online() {
            vec![id]
        } else {
            vec![]
        };
        m.deliver(json!({"op":"devices","peers":peers}));
    }
    fn sync(&self, id: &str) {
        let room = &self.rooms[&self.people[id].room];
        self.snapshot(&room.host);
        if room.host == id {
            for guest in &room.guests {
                self.snapshot(guest);
            }
        } else {
            self.snapshot(id);
        }
    }
    pub fn data(
        &mut self,
        id: &str,
        frame: Message,
        enabled: bool,
        turn: Option<&(dyn Fn(&str) -> Option<Value> + Send + Sync)>,
    ) -> Option<()> {
        let m = self.people.get(id)?;
        let room = &self.rooms[&m.room];
        let host = room.host == id;
        if let Message::Binary(ref b) = frame {
            if !(69..=60000).contains(&b.len()) {
                return None;
            }
            let peer = std::str::from_utf8(&b[..36]).ok()?;
            if !host && peer != id {
                return None;
            }
            if let Some(other) = self.partner(id, peer) {
                other.tx.send(frame);
            }
            return Some(());
        }
        let Message::Text(text) = frame else {
            return None;
        };
        let v: Value = serde_json::from_str(&text).ok()?;
        let peer = v["peer"].as_str().unwrap_or("");
        if enabled && let Some(op) = v["signal"].as_str() {
            match op {
                "allow" if host && room.guests.iter().any(|p| p == peer) => {
                    let guest = self.people.get_mut(peer)?;
                    if !guest.approved {
                        guest.approved = true;
                        guest.tx.json(json!({"signal":"allowed"}));
                    }
                }
                "turn" if !host && m.approved && Instant::now() >= m.turn_next => {
                    let guest = id;
                    let host = &self.people[&room.host];
                    if let Some((issue, owner)) = turn.zip(room.owner.as_deref()) {
                        let Some(host_ice) = issue(owner) else {
                            let denied =
                                json!({"signal":"turn-denied","reason":"turnQuota","peer":guest});
                            host.tx.json(denied.clone());
                            m.tx.json(denied);
                            self.people.get_mut(id)?.turn_next =
                                Instant::now() + Duration::from_secs(10);
                            return Some(());
                        };
                        let guest_ice = host_ice.clone();
                        host.tx
                            .json(json!({"signal":"turn-grant","peer":guest,"ice":host_ice}));
                        m.tx.json(json!({"signal":"turn-grant","peer":guest,"ice":guest_ice}));
                    } else {
                        m.tx.json(json!({"signal":"turn-denied","peer":guest}));
                    }
                    self.people.get_mut(id)?.turn_next = Instant::now() + Duration::from_secs(10);
                }
                "ticket" if m.approved && Instant::now() >= m.next => {
                    let m = self.people.get_mut(id)?;
                    let client = random::<16>();
                    let ticket = random::<32>();
                    if let Some(old) = m.ticket.replace(client.clone()) {
                        self.grants.remove(&old);
                    }
                    m.next = Instant::now() + Duration::from_millis(500);
                    self.grants.insert(
                        client.clone(),
                        Grant {
                            peer: id.into(),
                            hash: Sha256::digest(ticket.as_bytes()).into(),
                            until: Instant::now() + Duration::from_secs(20),
                        },
                    );
                    m.tx.json(json!({"signal":"grant","clientId":client,"scope":room.scope,"ticket":ticket}));
                }
                "ack" | "rtc" if m.approved => {
                    if let Some(other) = self.partner(id, peer).filter(|o| o.approved)
                        && let Some(n) = seq(&v["n"])
                    {
                        if op == "ack" {
                            other.tx.json(json!({"signal":"ack","peer":peer,"n":n}));
                        } else if sealed(&v["data"]) {
                            other
                                .tx
                                .json(json!({"signal":"rtc","peer":peer,"n":n,"data":v["data"]}));
                        }
                    }
                }
                _ => {}
            }
        } else if host && let Some(to) = v["close"].as_str() {
            if room.guests.iter().any(|p| p == to) {
                self.leave(to);
            }
        } else {
            let data = v["data"].as_str()?;
            let to = if host { peer } else { id };
            if let Some(other) = self.partner(id, to) {
                other.tx.json(json!({"peer":to,"data":data}));
            }
        }
        Some(())
    }
    pub fn login(
        &mut self,
        client: &str,
        pass: &[u8],
        origin: &Option<String>,
        tx: Out,
    ) -> Option<(String, String)> {
        let grant = self.grants.get(client)?;
        let m = self.people.get_mut(&grant.peer)?;
        if grant.until <= Instant::now()
            || &m.origin != origin
            || !m.approved
            || !bool::from(grant.hash.ct_eq(&Sha256::digest(pass)))
        {
            return None;
        }
        let peer = self.grants.remove(client)?.peer;
        m.ticket = None;
        let topic = format!("i-share/v1/{}/{client}", self.rooms[&m.room].scope);
        if let Some(old) = m.mq.replace(Link {
            client: client.into(),
            down: format!("{topic}/down"),
            tx,
            subscribed: false,
        }) {
            old.tx.stop();
        }
        Some((peer, format!("{topic}/up")))
    }
    pub fn packet(&mut self, id: &str, client: &str, up: &str, header: u8, b: &[u8]) -> Option<()> {
        let m = self.people.get_mut(id)?;
        let link = m.mq.as_mut().filter(|l| l.client == client)?;
        let until = Instant::now() + Duration::from_secs(60);
        if header == 224 && b.is_empty() {
            m.online_until = None;
            m.mq = None;
            self.sync(id);
            return None;
        }
        if !link.subscribed {
            if header != 130 {
                return None;
            }
            link.tx.send(mqtt::subscribe(b, &link.down)?);
            link.subscribed = true;
            m.online_until = Some(until);
            self.sync(id);
        } else if header == 192 && b.is_empty() && m.online_until? > Instant::now() {
            m.online_until = Some(until);
            link.tx.send(Message::Binary(vec![208, 0].into()));
        } else if header == 48 && m.online() {
            let v = mqtt::publish(b, up)?;
            match v["op"].as_str()? {
                "sync" => self.snapshot(id),
                "rtc" if sealed(&v["data"]) => {
                    let peer = v["peer"].as_str()?;
                    let n = seq(&v["n"])?;
                    if let Some(other) = self.partner(id, peer).filter(|m| m.approved && m.online())
                    {
                        other.deliver(json!({"op":"rtc","peer":peer,"n":n,"data":v["data"]}));
                    }
                }
                _ => return None,
            }
        } else {
            return None;
        }
        Some(())
    }
    pub fn detach(&mut self, id: &str, client: &str) {
        if let Some(m) = self.people.get_mut(id)
            && m.mq.as_ref().is_some_and(|l| l.client == client)
        {
            m.mq = None;
        }
    }
    pub fn sweep(&mut self) {
        let now = Instant::now();
        self.grants.retain(|_, t| t.until > now);
        let mut expired = vec![];
        for (id, m) in &mut self.people {
            if m.online_until.is_some_and(|t| t <= now) {
                m.online_until = None;
                if m.mq.as_ref().is_some_and(|mq| mq.subscribed)
                    && let Some(link) = m.mq.take()
                {
                    link.tx.stop();
                }
                expired.push(id.clone());
            }
        }
        for id in expired {
            self.sync(&id);
        }
    }
}
