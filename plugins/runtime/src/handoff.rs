use crate::{paths::AppPaths, state};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const LIMIT: usize = 16 * 1024 * 1024;
const TEXT_LIMIT: usize = 8192;
const HELP: &str = "i handoff register PEER SESSION (in the recipient workspace)
i handoff register-adapter PEER OWNER [ALLOWED-INBOUND-RECIPIENT...]
i handoff rotate-adapter PEER
i handoff send FROM TO TEXT [ID]
i handoff inbox PEER
i handoff accept PEER ID
i handoff reply PEER ID completed|blocked|failed|cancelled TEXT
i handoff adapter PEER (reads one JSON request from stdin; needs I_HANDOFF_TOKEN)";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Peer {
    Local {
        workspace: PathBuf,
        session: String,
    },
    Adapter {
        digest: String,
        inbound: Vec<String>,
        #[serde(default)]
        owner: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Completed,
    Blocked,
    Failed,
    Cancelled,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Reply {
    outcome: Outcome,
    text: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Task {
    id: String,
    from: String,
    to: String,
    text: String,
    created_at: u64,
    #[serde(default)]
    dispatch_at: Option<u64>,
    submitted_at: Option<u64>,
    accepted_at: Option<u64>,
    reply: Option<Reply>,
    replied_at: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Mailbox {
    version: u8,
    peers: BTreeMap<String, Peer>,
    tasks: BTreeMap<String, Task>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Send {
        to: String,
        text: String,
        id: Option<String>,
    },
    Inbox,
    Claim {
        id: String,
    },
    Submitted {
        id: String,
    },
    Accept {
        id: String,
    },
    Reply {
        id: String,
        outcome: Outcome,
        text: String,
    },
}

fn slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
}

fn text(value: &str) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && value.len() <= TEXT_LIMIT && !value.contains('\0'),
        "invalid handoff text"
    );
    Ok(())
}

fn task_id(value: &str) -> Result<String> {
    let id = Uuid::parse_str(value).context("invalid handoff ID")?;
    ensure!(!id.is_nil(), "invalid handoff ID");
    Ok(id.to_string())
}

fn hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

fn token_matches(expected: &str, supplied: &str) -> bool {
    supplied.len() == 64
        && expected.len() == 64
        && expected
            .bytes()
            .zip(hash(supplied).bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

impl Mailbox {
    fn open(path: &Path) -> Result<Self> {
        if !path.try_exists()? {
            return Ok(Self {
                version: 1,
                peers: BTreeMap::new(),
                tasks: BTreeMap::new(),
            });
        }
        let value: Self = serde_json::from_slice(&state::read_bounded(path, LIMIT)?)?;
        ensure!(value.version == 1, "unsupported handoff store version");
        Ok(value)
    }

    fn register(&mut self, name: &str, peer: Peer) -> Result<()> {
        ensure!(
            slug(name) && self.peers.len() < 256,
            "invalid peer name or peer registry full"
        );
        ensure!(
            !self.peers.contains_key(name),
            "peer already exists; choose a different name"
        );
        self.peers.insert(name.to_owned(), peer);
        Ok(())
    }

    fn actor(&self, name: &str, cwd: &Path, token: Option<&str>) -> Result<bool> {
        match (self.peers.get(name), token) {
            (Some(Peer::Local { workspace, .. }), None) if workspace == cwd => Ok(false),
            (
                Some(Peer::Adapter {
                    digest,
                    owner: Some(owner),
                    ..
                }),
                Some(token),
            ) if matches!(self.peers.get(owner), Some(Peer::Local { .. }))
                && token_matches(digest, token) =>
            {
                Ok(true)
            }
            _ => bail!("handoff peer is not authorized by this workspace or adapter token"),
        }
    }

    fn request(
        &mut self,
        actor: &str,
        adapter: bool,
        request: Request,
        now: u64,
    ) -> Result<(Value, bool)> {
        match request {
            Request::Send {
                to,
                text: content,
                id,
            } => {
                text(&content)?;
                ensure!(to != actor, "choose another handoff peer");
                ensure!(self.peers.contains_key(&to), "unknown handoff peer");
                // Inbound task creation is not implicit in a result-only grant.
                ensure!(
                    !adapter || matches!(self.peers.get(&to), Some(Peer::Local { .. })),
                    "adapter can only send to a local peer"
                );
                if adapter {
                    // Grants default to replies only. A trusted operator explicitly enables inbound tasks.
                    ensure!(
                        self.may_send(actor, &to),
                        "adapter has no grant to send tasks to this peer"
                    );
                }
                let id = id
                    .as_deref()
                    .map(task_id)
                    .transpose()?
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                if let Some(task) = self.tasks.get(&id) {
                    ensure!(
                        task.from == actor && task.to == to && task.text == content,
                        "handoff ID already used"
                    );
                    return Ok((task_value(task), false));
                }
                ensure!(
                    self.tasks.len() < 2000,
                    "handoff inbox full; no existing tasks were discarded"
                );
                let task = Task {
                    id: id.clone(),
                    from: actor.into(),
                    to,
                    text: content,
                    created_at: now,
                    dispatch_at: None,
                    submitted_at: None,
                    accepted_at: None,
                    reply: None,
                    replied_at: None,
                };
                let value = task_value(&task);
                self.tasks.insert(id, task);
                Ok((value, true))
            }
            Request::Inbox => {
                let mut tasks: Vec<_> = self
                    .tasks
                    .values()
                    .filter(|task| task.from == actor || task.to == actor)
                    .collect();
                tasks.sort_by(|a, b| {
                    b.created_at
                        .cmp(&a.created_at)
                        .then_with(|| a.id.cmp(&b.id))
                });
                Ok((
                    json!(tasks.into_iter().map(task_value).collect::<Vec<_>>()),
                    false,
                ))
            }
            Request::Claim { id } => {
                ensure!(adapter, "only an adapter may claim external dispatch");
                let task = self.recipient_task(actor, &id)?;
                let claimed = task.dispatch_at.is_none()
                    && task.submitted_at.is_none()
                    && task.accepted_at.is_none();
                if claimed {
                    task.dispatch_at = Some(now);
                }
                Ok((
                    json!({"claimed": claimed, "task": task_value(task)}),
                    claimed,
                ))
            }
            Request::Submitted { id } => {
                ensure!(adapter, "only an adapter may record an external submission");
                let task = self.recipient_task(actor, &id)?;
                let change = task.submitted_at.is_none()
                    && task.accepted_at.is_none()
                    && task.reply.is_none();
                if change {
                    task.submitted_at = Some(now);
                }
                Ok((task_value(task), change))
            }
            Request::Accept { id } => {
                let task = self.recipient_task(actor, &id)?;
                let change = task.accepted_at.is_none() && task.reply.is_none();
                if change {
                    task.accepted_at = Some(now);
                }
                Ok((task_value(task), change))
            }
            Request::Reply {
                id,
                outcome,
                text: content,
            } => {
                text(&content)?;
                let task = self.recipient_task(actor, &id)?;
                ensure!(
                    task.accepted_at.is_some()
                        || (adapter && task.dispatch_at.is_some() && outcome != Outcome::Completed),
                    "accept the handoff before replying"
                );
                let reply = Reply {
                    outcome,
                    text: content,
                };
                if let Some(previous) = &task.reply {
                    ensure!(*previous == reply, "handoff already has a result");
                    return Ok((task_value(task), false));
                }
                task.reply = Some(reply);
                task.replied_at = Some(now);
                Ok((task_value(task), true))
            }
        }
    }

    fn recipient_task(&mut self, actor: &str, id: &str) -> Result<&mut Task> {
        self.tasks
            .get_mut(&task_id(id)?)
            .filter(|task| task.to == actor)
            .context("handoff not found in this inbox")
    }

    fn may_send(&self, actor: &str, to: &str) -> bool {
        matches!(self.peers.get(actor), Some(Peer::Adapter { inbound, .. }) if inbound.iter().any(|peer| peer == to))
    }
}

fn task_value(task: &Task) -> Value {
    let mut value = json!(task);
    value["status"] = if let Some(reply) = &task.reply {
        json!(reply.outcome)
    } else if task.accepted_at.is_some() {
        json!("accepted")
    } else if task.submitted_at.is_some() {
        json!("submitted")
    } else if task.dispatch_at.is_some() {
        json!("dispatching")
    } else {
        json!("queued")
    };
    value
}

fn call(
    args: &[&str],
    mailbox: &mut Mailbox,
    cwd: &Path,
    request: Option<Request>,
) -> Result<(Value, bool)> {
    let local = |mailbox: &mut Mailbox, peer: &str, request| {
        mailbox.actor(peer, cwd, None)?;
        mailbox.request(peer, false, request, now()?)
    };
    match args {
        ["register", name, session] => {
            ensure!(slug(session), "invalid session name");
            mailbox.register(
                name,
                Peer::Local {
                    workspace: cwd.to_owned(),
                    session: (*session).into(),
                },
            )?;
            Ok((json!({"peer":name,"workspace":cwd,"session":session}), true))
        }
        ["register-adapter", name, owner, targets @ ..] => {
            mailbox
                .actor(owner, cwd, None)
                .context("register from the owner workspace")?;
            ensure!(targets.len() <= 32, "too many inbound grants");
            for target in targets {
                mailbox.actor(target, cwd, None).with_context(|| {
                    format!("inbound grant requires an owner-workspace peer: {target}")
                })?;
            }
            let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            mailbox.register(
                name,
                Peer::Adapter {
                    digest: hash(&token),
                    inbound: targets.iter().map(|s| (*s).into()).collect(),
                    owner: Some((*owner).into()),
                },
            )?;
            Ok((json!({"peer":name,"owner":owner,"token":token}), true))
        }
        ["rotate-adapter", name] => {
            let Some(Peer::Adapter {
                owner: Some(owner), ..
            }) = mailbox.peers.get(*name)
            else {
                bail!("unknown adapter or adapter has no owner")
            };
            mailbox
                .actor(owner, cwd, None)
                .context("rotate from the owner workspace")?;
            let Some(Peer::Adapter { digest, .. }) = mailbox.peers.get_mut(*name) else {
                bail!("unknown adapter")
            };
            let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            *digest = hash(&token);
            Ok((json!({"peer":name,"token":token}), true))
        }
        ["send", from, to, content, ids @ ..] if ids.len() <= 1 => local(
            mailbox,
            from,
            Request::Send {
                to: (*to).into(),
                text: (*content).into(),
                id: ids.first().map(|id| (*id).into()),
            },
        ),
        ["inbox", peer] => local(mailbox, peer, Request::Inbox),
        ["accept", peer, id] => local(mailbox, peer, Request::Accept { id: (*id).into() }),
        ["reply", peer, id, result, content] => {
            let outcome =
                serde_json::from_value(json!(result)).context("invalid handoff outcome")?;
            local(
                mailbox,
                peer,
                Request::Reply {
                    id: (*id).into(),
                    outcome,
                    text: (*content).into(),
                },
            )
        }
        ["adapter", peer] => {
            let token = env::var("I_HANDOFF_TOKEN").context("missing adapter token")?;
            mailbox.actor(peer, cwd, Some(&token))?;
            mailbox.request(
                peer,
                true,
                request.context("missing adapter request")?,
                now()?,
            )
        }
        _ => bail!("{HELP}"),
    }
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

pub(crate) fn cli(args: &[String]) -> Result<i32> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    if args.is_empty() || matches!(args.as_slice(), ["--help" | "-h"]) {
        println!("{HELP}");
        return Ok(0);
    }
    let request = if matches!(args.as_slice(), ["adapter", _]) {
        let mut input = Vec::new();
        io::stdin()
            .lock()
            .take(64 * 1024 + 1)
            .read_to_end(&mut input)?;
        ensure!(input.len() <= 64 * 1024, "handoff request too large");
        Some(serde_json::from_slice(&input)?)
    } else {
        None
    };
    let paths = AppPaths::desktop()?;
    fs::create_dir_all(&paths.data_dir)?;
    let file = state::inside(&paths.data_dir, Path::new("handoff-v1.json"))?;
    let lock = state::inside(&paths.data_dir, Path::new("handoff-v1.lock"))?;
    let result = {
        let _guard = state::Lock::acquire(&lock)?;
        let mut mailbox = Mailbox::open(&file)?;
        let cwd = dunce::canonicalize(env::current_dir()?)?;
        let (result, changed) = call(&args, &mut mailbox, &cwd, request)?;
        if changed {
            let value = serde_json::to_value(&mailbox)?;
            ensure!(
                serde_json::to_vec_pretty(&value)?.len() <= LIMIT,
                "handoff storage limit reached"
            );
            state::atomic(&file, &value)?;
        }
        result
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &result)?;
    writeln!(output)?;
    Ok(0)
}
