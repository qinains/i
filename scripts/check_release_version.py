import argparse
import hashlib
import os
import shutil
from pathlib import Path
import tomllib


def validate(tag, version):
    expected = f"v{version}"
    if tag != expected:
        raise ValueError(f"release tag must match Cargo.toml: expected {expected!r}, got {tag!r}")


TARGETS = tuple(f'{arch}-{os_name}' for arch in ('aarch64', 'x86_64')
                for os_name in ('apple-darwin', 'unknown-linux-gnu', 'pc-windows-msvc'))


def archives(target, version):
    extension = 'zip' if 'windows' in target else 'tar.gz'
    return f'i-{version}-{target}-min-size.{extension}', f'i-connections-{target}.zip'


def assemble(root, version):
    source = root / 'artifacts'
    if set(source.iterdir()) != {source / f'packages-{target}' for target in TARGETS}:
        raise ValueError('unexpected or missing target')
    verified = []
    for target in TARGETS:
        folder = source / f'packages-{target}'
        names = archives(target, version)
        if folder.is_symlink() or set(folder.iterdir()) != {
                folder / (name + suffix) for name in names for suffix in ('', '.sha256')}:
            raise ValueError(f'unexpected release layout: {target}')
        for name in names:
            package, checksum = folder / name, folder / (name + '.sha256')
            for path in (package, checksum):
                if path.is_symlink() or not path.is_file() or not path.stat().st_size:
                    raise ValueError(f'invalid file: {path}')
            with package.open('rb') as binary:
                digest = hashlib.file_digest(binary, 'sha256').hexdigest()
            if checksum.read_text('ascii').splitlines() != [f'{digest}  {name}']:
                raise ValueError(f'checksum mismatch: {name}')
            verified.extend((package, checksum))
    destination = root / 'release'
    destination.mkdir()
    for path in verified:
        shutil.copyfile(path, destination / path.name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument('--assemble', action='store_true')
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    validate(os.environ.get("RELEASE_TAG", ""), manifest["package"]["version"])
    if args.assemble:
        assemble(root, manifest["package"]["version"])
