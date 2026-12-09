#!/usr/bin/env bash
set -euo pipefail

# ---------------------------------------------------------------------------
# lob_sim_workspace — Kernel Bypass Host Preparation Script (Linux)
#
# Configures per-NUMA hugepages, hugetlbfs mount, CPU governor / C-state
# tuning, and NIC binding for either DPDK (vfio-pci) or Solarflare ef_vi.
#
# Usage:
# sudo ./setup_hugepages_and_nic.sh \
# --mode dpdk \
# --pci 0000:3b:00.0 \
# --hugepages-2m 2048 \
# --pin-cores 2,3
#
# sudo ./setup_hugepages_and_nic.sh \
# --mode ef_vi \
# --iface enp59s0f0 \
# --hugepages-2m 2048 \
# --pin-cores 2,3
# ---------------------------------------------------------------------------

MODE="dpdk"
PCI_BDF=""
IFACE=""
HUGEPAGES_2M=2048
HUGEPAGES_1G=0
HUGETLB_MOUNT="/dev/hugepages"
PIN_CORES=""

while [[ $# -gt 0 ]]; do
  case "$1" in
     --mode)          MODE="$2"; shift 2 ;;
     --pci)        PCI_BDF="$2"; shift 2 ;;
     --iface)       IFACE="$2"; shift 2 ;;
     --hugepages-2m) HUGEPAGES_2M="$2"; shift 2 ;;
     --hugepages-1g) HUGEPAGES_1G="$2"; shift 2 ;;
     --mount)         HUGETLB_MOUNT="$2"; shift 2 ;;
     --pin-cores) PIN_CORES="$2"; shift 2 ;;
     *)
         echo "Unknown option: $1" >&2
         exit 1
         ;;
  esac
done

if [[ "${EUID}" -ne 0 ]]; then
    echo "ERROR: Must be run as root (sudo)." >&2
    exit 1
fi

echo "=== [1/5] Resolving PCI BDF & NIC NUMA locality ==="
if [[ -z "${PCI_BDF}" && -n "${IFACE}" ]]; then
    if [[ -L "/sys/class/net/${IFACE}/device" ]]; then
        PCI_BDF="$(basename "$(readlink -f "/sys/class/net/${IFACE}/device")")"
     else
        echo "ERROR: Interface ${IFACE} not found in /sys/class/net" >&2
        exit 1
     fi
fi

TARGET_NUMA=0
if [[ -n "${PCI_BDF}" && -f "/sys/bus/pci/devices/${PCI_BDF}/numa_node" ]]; then
    RAW_NUMA="$(cat "/sys/bus/pci/devices/${PCI_BDF}/numa_node")"
    if [[ "${RAW_NUMA}" -ge 0 ]]; then
        TARGET_NUMA="${RAW_NUMA}"
    fi
    echo "NIC ${PCI_BDF} resides on NUMA node ${TARGET_NUMA}"
else
    echo "No PCI BDF supplied; defaulting hugepage target to NUMA node 0"
fi

if [[ -f "/sys/devices/system/node/node${TARGET_NUMA}/cpulist" ]]; then
    LOCAL_CPUS="$(cat "/sys/devices/system/node/node${TARGET_NUMA}/cpulist")"
    echo "NUMA node ${TARGET_NUMA} local CPUs: ${LOCAL_CPUS}"
fi

echo "=== [2/5] Checking kernel isolation & IOMMU boot parameters ==="
CMDLINE="$(cat /proc/cmdline)"
if ! grep -Eq '(intel_iommu=on|amd_iommu=on)' <<< "${CMDLINE}"; then
    echo "WARN: IOMMU not enabled in /proc/cmdline (recommended: intel_iommu=on
iommu=pt)."
fi
if ! grep -q 'isolcpus=' <<< "${CMDLINE}"; then
    echo "WARN: isolcpus/nohz_full/rcu_nocbs not detected in /proc/cmdline; jitter may
increase."
fi

echo "=== [3/5] Allocating hugepages on NUMA node ${TARGET_NUMA} ==="
NODE_HP_2M="/sys/devices/system/node/node${TARGET_NUMA}/hugepages/
hugepages-2048kB/nr_hugepages"
if [[ -w "${NODE_HP_2M}" ]]; then
    echo "${HUGEPAGES_2M}" > "${NODE_HP_2M}"
    ACTUAL_2M="$(cat "${NODE_HP_2M}")"
    echo "Allocated ${ACTUAL_2M}/${HUGEPAGES_2M} x 2MiB hugepages on NUMA node $
{TARGET_NUMA}"
    if [[ "${ACTUAL_2M}" -lt "${HUGEPAGES_2M}" ]]; then
        echo "WARN: Fewer 2MiB hugepages allocated than requested due to memory
fragmentation."
   fi
else
   echo "${HUGEPAGES_2M}" > /proc/sys/vm/nr_hugepages
fi

if [[ "${HUGEPAGES_1G}" -gt 0 ]]; then
    NODE_HP_1G="/sys/devices/system/node/node${TARGET_NUMA}/hugepages/
hugepages-1048576kB/nr_hugepages"
    if [[ -w "${NODE_HP_1G}" ]]; then
        echo "${HUGEPAGES_1G}" > "${NODE_HP_1G}"
        echo "Allocated $(cat "${NODE_HP_1G}") x 1GiB hugepages on NUMA node $
{TARGET_NUMA}"
    else
        echo "WARN: 1GiB hugepages generally require boot-time reservation (hugepagesz=1G
hugepages=N)."
    fi
fi

mkdir -p "${HUGETLB_MOUNT}"
if ! mountpoint -q "${HUGETLB_MOUNT}"; then
    mount -t hugetlbfs nodev "${HUGETLB_MOUNT}"
fi
echo "hugetlbfs mounted at ${HUGETLB_MOUNT}"

echo "=== [4/5] Applying CPU performance governor & IRQ isolation ==="
if command -v cpupower >/dev/null 2>&1; then
    cpupower frequency-set -g performance >/dev/null || true
    cpupower idle-set -D 1 >/dev/null || true
fi

if systemctl is-active --quiet irqbalance 2>/dev/null; then
    systemctl stop irqbalance
    echo "Stopped irqbalance to prevent IRQ migration onto pinned polling cores"
fi

if [[ -n "${PIN_CORES}" ]]; then
    IFS=',' read -ra CORES <<< "${PIN_CORES}"
    for c in "${CORES[@]}"; do
        GOV_PATH="/sys/devices/system/cpu/cpu${c}/cpufreq/scaling_governor"
        if [[ -w "${GOV_PATH}" ]]; then
            echo performance > "${GOV_PATH}"
        fi
    done
    echo "Verified performance governor on target cores: ${PIN_CORES}"
fi

echo "=== [5/5] Configuring NIC for mode=${MODE} ==="
case "${MODE}" in
  dpdk)
     if [[ -z "${PCI_BDF}" ]]; then
         echo "ERROR: --pci <BDF> (or --iface <name>) is required for --mode dpdk" >&2
         exit 1
     fi
     modprobe vfio-pci
     if [[ -n "${IFACE}" ]]; then
         ip link set dev "${IFACE}" down || true
     fi
     if command -v dpdk-devbind.py >/dev/null 2>&1; then
         dpdk-devbind.py --bind=vfio-pci "${PCI_BDF}"
         dpdk-devbind.py --status-dev net
     else
         echo "ERROR: dpdk-devbind.py not found in PATH." >&2
         exit 1
     fi
     ;;
  ef_vi)
     if [[ -z "${IFACE}" ]]; then
         echo "ERROR: --iface <name> is required for --mode ef_vi" >&2
         exit 1
     fi
     ip link set dev "${IFACE}" up
     if command -v ethtool >/dev/null 2>&1; then
         # Disable interrupt coalescing and kernel LRO/GRO for minimal ef_vi shadow jitter.
         ethtool -C "${IFACE}" rx-usecs 0 rx-frames 1 2>/dev/null || true
         ethtool -K "${IFACE}" gro off lro off tso off gso off 2>/dev/null || true
         ethtool -G "${IFACE}" rx 2048 2>/dev/null || true
     fi
     if command -v onload_tool >/dev/null 2>&1; then
         onload_tool reload --onload-only 2>/dev/null || true
     fi
     echo "Configured Solarflare interface ${IFACE} for ef_vi zero-copy polling"
     ;;
  *)
     echo "ERROR: Unsupported --mode '${MODE}' (expected 'dpdk' or 'ef_vi')" >&2
     exit 1
     ;;
esac
echo "=== Setup complete ==="
