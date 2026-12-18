"""Install or remove the per-user, run-on-login recovery check."""
import os
from pathlib import Path
import plistlib
import sys
import tempfile


def main(args):
    if sys.platform != "darwin" or args[:1] not in (["enable"], ["disable"]) or len(args) != 2:
        raise SystemExit("usage: python3 scripts/login_resume_macos.py enable|disable /path/to/i")
    action, path = args
    binary = Path(path).absolute()
    label = "com.lninl.i.resume"
    agent = Path.home() / "Library/LaunchAgents" / (label + ".plist")
    config = dict(Label=label, RunAtLoad=True, LimitLoadToSessionType="Aqua",
                  ProgramArguments=[str(binary), "--runtime", "console", "--login-restore"])
    if agent.is_symlink() or (agent.exists() and plistlib.loads(agent.read_bytes()) != config):
        raise SystemExit(f"Refusing to replace unrelated agent: {agent}")
    if action == "disable":
        agent.unlink(missing_ok=True)
    elif not agent.exists():
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise SystemExit(f"Not executable: {binary}")
        agent.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(dir=agent.parent) as tmp:
            plistlib.dump(config, tmp)
            tmp.flush()
            os.fsync(tmp.fileno())
            os.link(tmp.name, agent)
    print(action, agent)


if __name__ == "__main__":
    main(sys.argv[1:])
