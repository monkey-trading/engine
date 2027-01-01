"""Writes the `node.toml` of an SEV-SNP guest from `config/anvil.toml`, for `scripts/snp-local-chain.sh`.

The script takes `config/anvil.toml` and replaces these settings:
- The TEE provider becomes `configfs_tsm` with the given processor, for real attestation. The node seals its keys under
  `/data/keys`, and the operator delivers secrets on a listener at `0.0.0.0:9472`.
- The CPU model that a peer guest's quote may come from is Siena, under the given product name. Its minimum TCB
  values are all zero.
- Each path that starts with `data/anvil/` moves under `/data/`.
- The API and the metrics listener listen on every address.
- The three custody providers and the checkpoint endpoint are reached over TLS at the given RPC host, on four ports.
- A deposit is credited at the `latest` finality tag.
- The given vault, USDC token, MONKEY minter, checkpoint relayer and operator public key replace the source's.
- The Critical alert URL is read from the delivered secret `alerts_critical_url`.
- A `[checkpoints]` section is appended. It sets the checkpoint endpoint to the fourth port, the relayer, a retry
  interval of 5 s and an RPC timeout of 5 s.

The script stops with an assertion error when `config/anvil.toml` lacks a setting that it replaces.
`crates/node/tests/snp_guest_config.rs` loads the file that the script writes.

Usage: python3 -I scripts/snp-node-config.py <anvil.toml> <out> <rpc-host> <vault> <usdc> <minter>
       <relayer> <operator-public-key> <processor> <product-name> <custody-port> <custody-port>
       <custody-port> <checkpoint-port>
"""

import sys
from pathlib import Path

source, target, host, vault, usdc, minter, relayer, public_key, processor, product_name, *ports = sys.argv[1:]
assert len(ports) == 4, "four ports: three custody providers and the checkpoint endpoint"
text = Path(source).read_text()
old_key = text.split('public_key = "', 1)[1].split('"', 1)[0]
for literal, replacement in {
    '[node]\nlisten = "127.0.0.1:8080"': '[node]\nlisten = "0.0.0.0:8080"',
    '"data/anvil/': '"/data/',
    'provider = "mock"\nuse_published_mock_key = true # Public development identity; forbidden with real attestation.':
        'provider = "configfs_tsm"\nprocessor = "%s"\n\n'
        '# The CPU model a peer guest\'s quote may come from: Siena, as its VCEK names it, with no TCB\n'
        '# floor on this local chain. release.toml lists the same model.\n'
        '[[tee.cpu_models]]\nproduct_name = "%s"\nfamily = 0x19\nmodel = 0xA0\nstepping = 0x02\n'
        'minimum_tcb = { boot_loader = 0, tee = 0, snp = 0, microcode = 0 }\n\n'
        '[tee.sealing]\ndir = "/data/keys"\n\n'
        '# Where the operator delivers secrets, such as the Critical alert route.\n'
        '[tee.sealing.secrets]\nlisten = "0.0.0.0:9472"' % (processor, product_name),
    old_key: public_key,
    'vault = "0xe7f1725E7734CE288F8367e1Bb143E90bb3F0512"': 'vault = "%s"' % vault,
    'usdc = "0x5FbDB2315678afecb367f032d93F642f64180aa3"': 'usdc = "%s"' % usdc,
    'minter = "0x9fE46736679d2D9a65F0992F2272dE9f3c7fa6e0"': 'minter = "%s"' % minter,
    '"http://127.0.0.1:8545"': '"https://%s:%s"' % (host, ports[0]),
    '"http://127.0.0.1:8546"': '"https://%s:%s"' % (host, ports[1]),
    '"http://127.0.0.1:8547"': '"https://%s:%s"' % (host, ports[2]),
    'url_env = "ENGINE_ALERTS_CRITICAL_URL"': 'url_secret = "alerts_critical_url"',
    # The node credits a deposit once its block is `confirmations` blocks below the finality tag. A node whose TEE
    # provider is not the mock rejects any tag other than `latest`.
    'finality_tag = "safe"': 'finality_tag = "latest"',
    '[metrics]\nlisten = "127.0.0.1:9464"': '[metrics]\nlisten = "0.0.0.0:9464"',
}.items():
    assert text.count(literal) >= 1, literal
    text = text.replace(literal, replacement)
text += """
# The vault names the release that opens the keys; Anvil signs the relayer's transactions.
[checkpoints]
rpc_url = "https://%s:%s"
relayer = "%s"
retry_interval = "5s"
rpc_timeout = "5s"
""" % (host, ports[3], relayer)
Path(target).write_text(text)
