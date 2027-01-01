#!/usr/bin/env bash
# This script launches the enclave image as an AMD SEV-SNP guest with Secure TSC (`ops/runbooks/sev-snp-host.md`).
#
# The vCPU count and type, the guest policy and the kernel command line come from the image's `measurement.json`. The
# launch digest was computed for those values, so the guest's attestation report carries the `launch_digest` of
# `measurement.json`. Before the script reads `measurement.json`, it checks the image's files against the image's
# `SHA256SUMS`. QEMU runs in the foreground, with the guest's serial console on standard output. QEMU exits when the
# guest powers off, which the guest does when the engine exits.
#
# The script does not build the image, which `scripts/build-image.sh` does. It does not create the disks, which must
# exist. It does not check the host, which `scripts/snp-host-check.sh` does.
#
# Usage: scripts/snp-launch.sh [options] <image-dir> <data-disk> <log-disk>
#
# The log disk is the guest's second virtio disk. The image's init mounts it at `/data/log`, apart from the data disk's
# device. With `--initrd`, the initramfs has its own init, which mounts what it needs. The log disk is then optional.
# The benchmark guest mounts it at `/log` when it is given.
#
# Options:
#   --memory <size>          The guest's memory, in QEMU's syntax. It is 4G by default. The launch digest does not
#                            cover the memory.
#   --forward <host>:<guest> Forwards TCP from `[address:]port` on the host to the guest's port. The address is
#                            127.0.0.1 unless given. The option may be repeated. It cannot be combined with `--tap`.
#   --tap <ifname>,<mac>     Attaches the guest to the host's TAP device with this lower-case MAC, in place of QEMU's
#                            user networking. The guest then has an address of its own, and sees each peer under the
#                            peer's own address. The host's DHCP server gives the address.
#   --initrd <file>          Boots this initramfs in place of the image's, as the benchmark guest does. The launch
#                            digest then differs from `measurement.json`'s.
#   --smp <count>            Sets the vCPU count in place of `measurement.json`'s. It needs `--initrd`.
#   --dry-run                Prints the QEMU command and does not run it.
#
# The variable `QEMU` names the QEMU binary, which is `qemu-system-x86_64` by default. The binary needs the
# `secure-tsc` property on its `sev-snp-guest` object, which `scripts/snp-host-check.sh` checks.

set -euo pipefail

usage() {
  echo "usage: $0 [--memory <size>] [--forward [<address>:]<port>:<guest-port>]... | [--tap <ifname>,<mac>] [--initrd <file> [--smp <count>]] [--dry-run] <image-dir> <data-disk> [<log-disk>]" >&2
  exit 2
}

memory=4G
forwards=()
tap=
initrd=
smp=
dry_run=
args=()
while [[ $# -gt 0 ]]; do
  case $1 in
    --memory) memory=${2:?}; shift 2 ;;
    --forward) forwards+=("${2:?}"); shift 2 ;;
    --tap) tap=${2:?}; shift 2 ;;
    --initrd) initrd=${2:?}; shift 2 ;;
    --smp) smp=${2:?}; shift 2 ;;
    --dry-run) dry_run=1; shift ;;
    -*) echo "unknown option: $1" >&2; usage ;;
    *) args+=("$1"); shift ;;
  esac
done
[[ ${#args[@]} -eq 3 || (-n "$initrd" && ${#args[@]} -eq 2) ]] || usage
image=${args[0]}
disk=${args[1]}
log_disk=${args[2]-}
[[ -z "$smp" || -n "$initrd" ]] || { echo "--smp changes the launch digest, so it needs --initrd" >&2; exit 2; }
[[ -f "$disk" ]] || { echo "no data disk at $disk" >&2; exit 1; }
if [[ (-z "$initrd" || -n "$log_disk") && ! -f "$log_disk" ]]; then
  echo "no log disk at $log_disk" >&2
  exit 1
fi

# Checks every file that SHA256SUMS lists, so that the launch reads the files that the image's build hashed.
(cd "$image" && sha256sum --quiet -c SHA256SUMS) || { echo "the files in $image do not match its SHA256SUMS" >&2; exit 1; }

measurement="$image/measurement.json"
field() { jq -er ".$1" "$measurement"; }
[[ "$(field vmm_type)" == QEMU ]] || { echo "measurement.json is for VMM $(field vmm_type), not QEMU" >&2; exit 1; }
# The SEV features value 0x201 sets SNPActive and SecureTSC. The option `secure-tsc=on` gives each vCPU Secure TSC.
[[ "$(field guest_features)" == 0x201 ]] || { echo "measurement.json's guest_features are $(field guest_features), not 0x201" >&2; exit 1; }
vcpus=$(field vcpus)
vcpu_type=$(field vcpu_type)
policy=$(field policy)
cmdline=$(field cmdline)

[[ -z "$tap" || ${#forwards[@]} -eq 0 ]] || { echo "--forward is for user networking, not --tap" >&2; exit 2; }
hostfwd=
for forward in ${forwards[@]+"${forwards[@]}"}; do
  IFS=: read -r -a parts <<< "$forward"
  case ${#parts[@]} in
    2) hostfwd+=",hostfwd=tcp:127.0.0.1:${parts[0]}-:${parts[1]}" ;;
    3) hostfwd+=",hostfwd=tcp:${parts[0]}:${parts[1]}-:${parts[2]}" ;;
    *) echo "--forward takes [<address>:]<port>:<guest-port>, not $forward" >&2; exit 2 ;;
  esac
done

netdev="user,id=net0$hostfwd"
nic=virtio-net-pci,netdev=net0,disable-legacy=on,iommu_platform=on,romfile=
if [[ -n "$tap" ]]; then
  IFS=, read -r ifname mac <<< "$tap"
  [[ "$ifname" =~ ^[A-Za-z0-9_-]+$ && "$mac" =~ ^([0-9a-f]{2}:){5}[0-9a-f]{2}$ ]] \
    || { echo "--tap takes <ifname>,<mac> with a lowercase MAC, not $tap" >&2; exit 2; }
  netdev="tap,id=net0,ifname=$ifname,script=no,downscript=no"
  nic+=",mac=$mac"
fi

if [[ -n "$initrd" ]]; then
  echo "booting $initrd: the launch digest will not be measurement.json's" >&2
fi
log_drive=()
# shellcheck disable=SC2054 # QEMU's options separate their values with commas.
if [[ -n "$log_disk" ]]; then
  log_drive=(-drive "if=none,id=log,format=raw,file=$log_disk"
    -device virtio-blk-pci,drive=log,disable-legacy=on,iommu_platform=on)
fi
# shellcheck disable=SC2054 # QEMU's options separate their values with commas.
command=(
  "${QEMU:-qemu-system-x86_64}" -enable-kvm -cpu "$vcpu_type" -smp "${smp:-$vcpus}" -m "$memory" -nographic -no-reboot
  -machine q35,confidential-guest-support=sev0
  -object "sev-snp-guest,id=sev0,policy=$policy,cbitpos=51,reduced-phys-bits=1,kernel-hashes=on,secure-tsc=on"
  -bios "$image/OVMF.fd" -kernel "$image/vmlinuz" -initrd "${initrd:-$image/initramfs.cpio.gz}"
  -append "$cmdline"
  -drive "if=none,id=data,format=raw,file=$disk"
  -device virtio-blk-pci,drive=data,disable-legacy=on,iommu_platform=on
  ${log_drive[@]+"${log_drive[@]}"}
  -netdev "$netdev"
  -device "$nic"
)
if [[ -n "$dry_run" ]]; then
  printf '%q ' "${command[@]}"
  echo
  exit 0
fi
exec "${command[@]}"
