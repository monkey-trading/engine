"""Writes a release's configurations and manifest into <out-dir>, for .github/workflows/release-build.yaml.

The script writes each configuration under `config/release/` as a file of the same name, in `<out-dir>`. That includes
production's configuration, staging's and any other deployment's. Each written file is the configuration followed by
`config/benchmark-publishers.toml` and `config/production-genesis.toml`.

The manifest, `release.toml`, is the format-2 manifest that `engine verify-attestation` reads. It holds these values:
- The image's launch digest, policy and guest features, from its `measurement.json`.
- The production configuration's `[[tee.cpu_models]]`, which the manifest writes as `[[cpu_models]]`.
- The SHA-256 of each configuration that takes those models.

A verifier and a peer enclave must take the same models at the same floors. A configuration whose `[[tee.cpu_models]]`
differ from production's therefore gets a manifest of its own, `release-<configuration>.toml`. That manifest is named
after the first such configuration in alphabetical order. Staging's configurations are an example, while their host's
firmware is below production's floor.

Every manifest describes the release's replay dispute guest in its `[guest]` table:
- `program` is the program hash that `engine-guest program` printed for the guest's ELF. The timelock records it for
  the release (`ReleasePrograms`).
- `elf_sha256` is the SHA-256 of the ELF.
- `prover_image` is the digest of the prover image that holds the guest, as `scripts/build-prover-image.sh` printed
  it.

Every manifest also records the digest of the watcher image as `image` in its `[watcher]` table. The watcher image
runs the release's `engine watch`, and `scripts/build-watcher-image.sh` prints its digest.

The script rejects these inputs:
- A measurement of an image other than the production variant.
- A measurement whose guest features lack SNPActive and SecureTSC.
- A `launch_digest` that is not 48 bytes of hexadecimal, or a `policy` or `guest_features` value that is not
  hexadecimal.
- A program hash that is not `0x` followed by 32 bytes of lower-case hexadecimal.
- An image digest, the prover image's or the watcher image's, that is not `sha256:` followed by 32 bytes of
  lower-case hexadecimal.
- A release name that has a character other than a letter, a digit, a dot, a dash or an underscore.
- A `config/release/` directory that has no `production.toml`.
- Configurations of one vault whose `[[tee.cpu_models]]` differ, because the members of a deployment check each
  other's quotes.
- A configuration whose `[custody.sub_accounts]` pins other runtime code than the code that
  `contracts/test/fixtures/sub_account_code.json` holds for this tree's contracts.

With `--final`, for a tag, the script also rejects a configuration that still has an `# OWNER` or `# REPLACE` marker.
Without `--final`, it prints each marker as a warning.

With `--staging`, for a pre-release, the script writes only the configurations other than production's, and the
manifests that pin them. It never writes `release.toml`. It still reads production's configuration, so that it can
hold a staging configuration on production's vault to production's CPU models. With `--final`, it rejects a marker in
a staging configuration's own file under `config/release/`. It ignores the markers in production's file and in the
appended files, which every configuration shares.

`crates/node/tests/release_files.rs` runs the script and loads what it writes. The script needs Python 3.11 or later,
for `tomllib`.

Usage: python3 -I scripts/release-files.py [--final] [--staging] [--repo <dir>] --guest <elf> --guest-program <hash>
    --prover-image <digest> --watcher-image <digest> <name> <measurement.json> <out-dir>
"""

import argparse
import hashlib
import json
import re
import sys
import tomllib
from pathlib import Path

APPENDED = ("config/benchmark-publishers.toml", "config/production-genesis.toml")
CODE = "contracts/test/fixtures/sub_account_code.json"
MARKERS = ("# OWNER", "# REPLACE")
# The guest features that a verifier requires: SNPActive (bit 0) and SecureTSC (bit 9).
REQUIRED_FEATURES = 0x201


def fail(message):
    sys.exit(f"release-files: {message}")


def hex_field(measurement, key, digits=None):
    value = measurement.get(key)
    if not isinstance(value, str) or not re.fullmatch(r"(0x)?[0-9a-fA-F]+", value):
        fail(f"measurement.json's {key} is not hex: {value!r}")
    if digits is not None and len(value.removeprefix("0x")) != digits:
        fail(f"measurement.json's {key} is not {digits // 2} bytes: {value!r}")
    return value


def tcb_value(value):
    return "0" if value == 0 else f"0x{value:02X}"


def cpu_model(model):
    if not re.fullmatch(r"[A-Za-z0-9-]+", model["product_name"]):
        fail(f"an unexpected product name: {model['product_name']!r}")
    tcb = model["minimum_tcb"]
    floor = ", ".join(f"{part} = {tcb_value(tcb[part])}" for part in ("boot_loader", "tee", "snp", "microcode"))
    return (
        "[[cpu_models]]\n"
        f'product_name = "{model["product_name"]}"\n'
        f"family = 0x{model['family']:02X}\n"
        f"model = 0x{model['model']:02X}\n"
        f"stepping = 0x{model['stepping']:02X}\n"
        f"minimum_tcb = {{ {floor} }}\n"
    )


def check_code(repo, file, pinned):
    code = json.loads((repo / CODE).read_text())
    for key in ("factory_code_hash", "implementation_code_hash"):
        if str(pinned.get(key)).lower() != code[key].lower():
            fail(f"{file} pins [custody.sub_accounts] {key} {pinned.get(key)}, not the contracts' {code[key]} ({CODE})")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--final", action="store_true", help="refuse any marker left in a configuration")
    parser.add_argument("--staging", action="store_true", help="a pre-release: staging's configurations only")
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--guest", type=Path, required=True, help="the replay dispute guest's ELF")
    parser.add_argument("--guest-program", required=True, help="its program hash, as `engine-guest program` prints it")
    parser.add_argument("--prover-image", required=True, help="the prover image's digest, sha256:<hex>")
    parser.add_argument("--watcher-image", required=True, help="the watcher image's digest, sha256:<hex>")
    parser.add_argument("name")
    parser.add_argument("measurement", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9._-]+", args.name):
        fail(f"a release name is letters, digits, dots, dashes and underscores: {args.name!r}")

    if not re.fullmatch(r"0x[0-9a-f]{64}", args.guest_program):
        fail(f"the guest's program hash is 32 bytes of lower-case hex after 0x: {args.guest_program!r}")
    for image, digest in (("prover", args.prover_image), ("watcher", args.watcher_image)):
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
            fail(f"the {image} image's digest is 32 bytes of lower-case hex after sha256: {digest!r}")
    # The `[guest]` and `[watcher]` tables are the last tables of every manifest.
    images = (
        "\n[guest]\n"
        f'program = "{args.guest_program}"\n'
        f'elf_sha256 = "0x{hashlib.sha256(args.guest.read_bytes()).hexdigest()}"\n'
        f'prover_image = "{args.prover_image}"\n'
        "\n[watcher]\n"
        f'image = "{args.watcher_image}"\n'
    )

    measurement = json.loads(args.measurement.read_text())
    if measurement.get("variant") != "production":
        fail(f"measurement.json is of the {measurement.get('variant')!r} image, not the production one")
    digest = hex_field(measurement, "launch_digest", 96)
    policy = hex_field(measurement, "policy")
    features = hex_field(measurement, "guest_features")
    if int(features, 16) & REQUIRED_FEATURES != REQUIRED_FEATURES:
        fail(f"guest features {features} lack SNPActive and SecureTSC (0x201)")

    environments = sorted(path.stem for path in (args.repo / "config/release").glob("*.toml"))
    if "production" not in environments:
        fail("config/release/ holds no production.toml, whose [[tee.cpu_models]] the manifest takes")
    args.out.mkdir(parents=True, exist_ok=True)
    hashes, models, vaults, markers = {}, {}, {}, []
    for environment in environments:
        parts = [f"config/release/{environment}.toml", *APPENDED]
        text = b"".join((args.repo / part).read_bytes() for part in parts)
        file = f"{environment}.toml"
        released = not (args.staging and environment == "production")
        if released:
            (args.out / file).write_bytes(text)
            hashes[file] = hashlib.sha256(text).hexdigest()
        config = tomllib.loads(text.decode())
        models[environment] = config["tee"]["cpu_models"]
        vaults[environment] = (config["custody"]["chain_id"], config["custody"]["vault"].lower())
        pinned = config.get("custody", {}).get("sub_accounts")
        if pinned is not None:
            check_code(args.repo, file, pinned)
        # Under `--staging`, only the configuration's own file under `config/release/` is scanned for markers.
        scanned = text if not args.staging else (args.repo / parts[0]).read_bytes()
        for number, line in enumerate(scanned.decode().splitlines(), 1):
            if released and any(marker in line for marker in MARKERS):
                markers.append(f"{file}:{number}: {line.strip()}")

    # Production is first in the list, so that a configuration on production's vault is held to production's models.
    for environment in environments:
        first = next(other for other in ["production", *environments] if vaults[other] == vaults[environment])
        if environment != first and models[environment] != models[first]:
            fail(f"{environment}.toml's [[tee.cpu_models]] differ from {first}.toml's, which names the same vault")
    # Groups the configurations by their set of models. Production's set comes first, unless `--staging` leaves
    # production out. Each group lists the configurations that take its set.
    manifests = {} if args.staging else {"production": []}
    for environment in environments:
        if args.staging and environment == "production":
            continue
        same = next((other for other in manifests if models[other] == models[environment]), None)
        manifests.setdefault(environment if same is None else same, []).append(environment)
    if markers:
        if args.final:
            fail("a release names no configuration with a marker left:\n" + "\n".join(markers))
        # Prints one workflow annotation for the run's summary, and then each marker for the log.
        print(f"::warning::{len(markers)} markers are left in the configurations; a tag would be refused")
        for marker in markers:
            print(f"warning: a marker is left in {marker}", file=sys.stderr)

    for first, members in manifests.items():
        manifest = (
            "format = 2\n"
            f'name = "{args.name}"\n'
            f'launch_digest = "0x{digest.removeprefix("0x")}"\n'
            f'policy = "{policy}"\n'
            f'guest_features = "{features}"\n'
            + "".join("\n" + cpu_model(model) for model in models[first])
            + "\n[config_hashes]\n"
            + "".join(f'"{member}.toml" = "0x{hashes[f"{member}.toml"]}"\n' for member in members)
            + images
        )
        file = "release.toml" if first == "production" and not args.staging else f"release-{first}.toml"
        (args.out / file).write_text(manifest)
        print(f"# {file}\n{manifest}", end="")


main()
