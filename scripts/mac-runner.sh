#!/usr/bin/env bash
# Runs GitHub Actions jobs on an Apple silicon Mac, each in a throwaway
# macOS VM (aspec/devops/cicd.md, scripts/README.md):
#
#   scripts/mac-runner.sh token      # store the GitHub token in the keychain
#   scripts/mac-runner.sh setup      # install or repair; changes nothing that is right
#   scripts/mac-runner.sh status     # report; changes nothing
#   scripts/mac-runner.sh test-job   # one runner, one job, in the foreground
#   scripts/mac-runner.sh start      # one VM per slot, kept running by launchd
#   scripts/mac-runner.sh upgrade    # runner, VM image and pinned tools
#   scripts/mac-runner.sh stop       # after the running jobs; --now does not wait
#   scripts/mac-runner.sh uninstall
#
# A job never runs on the Mac itself. Each VM is cloned from the image,
# registered with GitHub for one job (a just-in-time runner), and deleted
# when the job ends. The GitHub token stays in the keychain: it is never
# written to a file, a log, a command line or a VM.
# Written for bash 3.2, as macOS ships it.
set -euo pipefail

# --- pins --------------------------------------------------------------------
# To raise one, change its version and its checksum together, from the
# release's own checksum file, in a pull request. `upgrade` installs them.
TART_VERSION=2.43.0
TART_SHA256=5816bc7d7c292bea1255a0f6a394d3765b07fe776ed899cf8e8de4459a2c1411
SOFTNET_VERSION=0.26.0
SOFTNET_SHA256=8469759f9cdfaaba52a150b629877985129308461702bc074c3ad7727837db82
RUSTUP_VERSION=1.29.4
RUSTUP_SHA256=217d1f3386b158fa54c14e234bf59b060abfb955d511e2603e94ace0467796f8
# The runner and the VM image are not pinned here: GitHub stops sending jobs
# to an old runner, and the image is rebuilt monthly. `upgrade` raises both.

HOME_DIR=${MAC_RUNNER_HOME:-$HOME/.mac-runner}
AGENTS_DIR=${MAC_RUNNER_LAUNCH_AGENTS:-$HOME/Library/LaunchAgents}
SOFTNET_BIN=${MAC_RUNNER_SOFTNET_BIN:-/usr/local/bin/softnet}
POLL=${MAC_RUNNER_POLL:-10}
BOOT_TIMEOUT=${MAC_RUNNER_BOOT_TIMEOUT:-300}
FAIL_SLEEP=${MAC_RUNNER_FAIL_SLEEP:-60}
MAX_IDLE=${MAC_RUNNER_MAX_IDLE:-43200}
# Seconds in a minute of `test-job --wait`: the tests shorten it.
MINUTE=${MAC_RUNNER_MINUTE:-60}
API=https://api.github.com
KEYCHAIN=mac-runner
PREFIX=mac-runner
AGENT=dev.prettysmart.mac-runner
CONFIG=$HOME_DIR/config
SHARE=$HOME_DIR/share
SETTINGS="REPO LABELS IMAGE VMS VM_CPU VM_MEMORY NETWORK HOST_BLOCK RUNNER_GROUP RUSTUP MIN_FREE_GB"

export TART_HOME=$HOME_DIR/tart
# Tart otherwise deletes cached images when the disk runs short.
export TART_NO_AUTO_PRUNE=1
PATH=$HOME_DIR/bin:$(dirname "$SOFTNET_BIN"):$PATH:/opt/homebrew/bin
export PATH

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  BOLD=$'\033[1m' RED=$'\033[31m' GREEN=$'\033[32m' YELLOW=$'\033[33m' RESET=$'\033[0m'
else
  BOLD='' RED='' GREEN='' YELLOW='' RESET=''
fi
NL=$'\n'
TAB=$'\t'
PROBLEMS=0
CHANGED=0

usage() {
  sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}
say() { printf '  %s\n' "$*"; }
ok() { printf '  %s✓%s %s\n' "$GREEN" "$RESET" "$*"; }
# Something setup or upgrade changed.
did() {
  printf '  %s+%s %s\n' "$GREEN" "$RESET" "$*"
  CHANGED=$((CHANGED + 1))
}
warn() { printf '  %s!%s %s\n' "$YELLOW" "$RESET" "$*"; }
# A problem, with the lines that say how to fix it.
bad() {
  printf '  %s✗%s %s\n' "$RED" "$RESET" "$1" >&2
  shift
  local line
  for line in "$@"; do printf '      %s\n' "$line" >&2; done
  PROBLEMS=$((PROBLEMS + 1))
}
die() {
  bad "$@"
  exit 1
}
log() { printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*"; }
now() { date +%s; }
today() { date -u +%Y-%m-%d; }

# --- settings ----------------------------------------------------------------
# Each is MAC_RUNNER_<NAME> in the environment, else the value `setup` saved,
# else a default. Only `setup` saves them.

valid_setting() {
  case $1 in
    REPO) [[ $2 =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] ;;
    LABELS) [[ $2 =~ ^[A-Za-z0-9_.-]+(,[A-Za-z0-9_.-]+)*$ ]] ;;
    IMAGE) [[ $2 =~ ^[a-z0-9.-]+/[a-z0-9._/-]+(:[A-Za-z0-9._-]+|@sha256:[0-9a-f]{64})$ ]] ;;
    VMS) [[ $2 =~ ^[12]$ ]] ;;
    VM_CPU | VM_MEMORY | RUNNER_GROUP | MIN_FREE_GB) [[ $2 =~ ^[1-9][0-9]*$ ]] ;;
    NETWORK) [[ $2 =~ ^(softnet|nat)$ ]] ;;
    HOST_BLOCK | RUSTUP) [[ $2 =~ ^[01]$ ]] ;;
    *) return 1 ;;
  esac
}

load_settings() {
  local name value env
  for name in $SETTINGS; do printf -v "$name" '%s' ''; done
  if [ -f "$CONFIG" ]; then
    while IFS='=' read -r name value; do
      case " $SETTINGS " in
        *" $name "*) if valid_setting "$name" "$value"; then printf -v "$name" '%s' "$value"; fi ;;
      esac
    done < "$CONFIG"
  fi
  for name in $SETTINGS; do
    env=MAC_RUNNER_$name
    value=${!env:-}
    [ -n "$value" ] || continue
    valid_setting "$name" "$value" || die "MAC_RUNNER_$name=$value is not a valid value"
    printf -v "$name" '%s' "$value"
  done
  LABELS=${LABELS:-self-hosted,macOS,ARM64,macos-latest}
  NETWORK=${NETWORK:-softnet}
  HOST_BLOCK=${HOST_BLOCK:-1}
  RUNNER_GROUP=${RUNNER_GROUP:-1}
  RUSTUP=${RUSTUP:-1}
  MIN_FREE_GB=${MIN_FREE_GB:-30}
}

need_repo() {
  [ -n "$REPO" ] || die "no repository is set" \
    "run: MAC_RUNNER_REPO=<owner>/<name> scripts/mac-runner.sh setup"
}

save_settings() {
  local name text=''
  for name in $SETTINGS; do text="$text$name=${!name}$NL"; done
  if [ -f "$CONFIG" ] && [ "$(cat "$CONFIG")$NL" = "$text" ]; then
    ok "settings: $CONFIG"
  else
    printf '%s' "$text" > "$CONFIG"
    did "saved the settings to $CONFIG"
  fi
}

# --- the Mac -----------------------------------------------------------------

host_facts() {
  OS_NAME=$(uname -s)
  ARCH=$(uname -m)
  OS_VERSION=$(sw_vers -productVersion 2> /dev/null || echo 0)
  OS_MAJOR=${OS_VERSION%%.*}
  MEM_MB=$(($(sysctl -n hw.memsize 2> /dev/null || echo 0) / 1048576))
  CPUS=$(sysctl -n hw.ncpu 2> /dev/null || echo 0)
}

# Apple allows two macOS VMs at a time on one Mac. Two need 16 GB.
default_sizes() {
  if [ -z "$VMS" ]; then
    if [ "$MEM_MB" -ge 15360 ]; then VMS=2; else VMS=1; fi
  fi
  # 3 GB stay with the Mac; no VM gets more than the image was built with.
  if [ -z "$VM_MEMORY" ]; then
    VM_MEMORY=$(((MEM_MB - 3072) / VMS / 256 * 256))
    [ "$VM_MEMORY" -le 8192 ] || VM_MEMORY=8192
  fi
  if [ -z "$VM_CPU" ]; then
    VM_CPU=$((CPUS / VMS))
    [ "$VM_CPU" -ge 4 ] || VM_CPU=4
  fi
  # A guest newer than the Mac's own macOS may not start.
  if [ -z "$IMAGE" ]; then
    case $OS_MAJOR in
      14) IMAGE=ghcr.io/cirruslabs/macos-sonoma-base:latest ;;
      15) IMAGE=ghcr.io/cirruslabs/macos-sequoia-base:latest ;;
      *) IMAGE=ghcr.io/cirruslabs/macos-tahoe-base:latest ;;
    esac
  fi
}

free_gb() { df -Pk "$HOME_DIR" | awk 'NR == 2 { print int($4 / 1048576) }'; }

check_host() {
  local tool
  [ "$OS_NAME" = Darwin ] && [ "$ARCH" = arm64 ] ||
    bad "this is $OS_NAME $ARCH: macOS VMs need an Apple silicon Mac"
  [ "$OS_MAJOR" -ge 14 ] 2> /dev/null ||
    bad "macOS $OS_VERSION is too old: tart exec needs macOS 14 or later"
  for tool in curl jq shasum tar security launchctl; do
    command -v "$tool" > /dev/null || bad "$tool is not installed"
  done
  if [ "$NETWORK" = softnet ] && [ "$OS_MAJOR" -lt 26 ] 2> /dev/null; then
    bad "Softnet $SOFTNET_VERSION, which keeps a VM off the local network, needs macOS 26 (this is $OS_VERSION)" \
      "upgrade macOS, or accept that jobs can reach the local network:" \
      "  MAC_RUNNER_NETWORK=nat scripts/mac-runner.sh setup"
  fi
  [ "$VM_MEMORY" -ge 4096 ] ||
    bad "$((MEM_MB / 1024)) GB of memory leaves a VM $VM_MEMORY MB: a macOS VM needs 4096"
  if [ "$VMS" = 2 ] && [ "$MEM_MB" -lt 15360 ]; then
    bad "two VMs need 16 GB of memory: this Mac has $((MEM_MB / 1024))"
  fi
}

# --- GitHub ------------------------------------------------------------------

token() { security find-generic-password -s "$KEYCHAIN" -a "$REPO" -w 2> /dev/null; }

# api METHOD PATH [BODY]: sets API_STATUS and API_BODY. The token reaches
# curl on its standard input, never on a command line.
api() {
  local tok out
  API_STATUS=000 API_BODY=''
  tok=$(token) || return 1
  [[ $tok =~ ^[A-Za-z0-9_]+$ ]] || return 1
  out=$(printf 'header = "Authorization: Bearer %s"\n' "$tok" |
    curl -sS --config - --max-time 30 -X "$1" \
      -H 'Accept: application/vnd.github+json' -H 'X-GitHub-Api-Version: 2022-11-28' \
      ${3:+-d "$3"} -w '\n%{http_code}' "$API$2" 2> /dev/null) || return 1
  API_STATUS=${out##*"$NL"}
  API_BODY=${out%"$NL"*}
  case $API_STATUS in 2*) return 0 ;; *) return 1 ;; esac
}

api_error() { printf '%s' "$API_BODY" | jq -r '.message // empty' 2> /dev/null || true; }

check_token() {
  if ! token > /dev/null; then
    bad "no GitHub token for $REPO in the keychain" "run: scripts/mac-runner.sh token"
  elif api GET "/repos/$REPO/actions/runners?per_page=1"; then
    ok "GitHub token: can manage the runners of $REPO"
  else
    bad "GitHub refused the token for $REPO (HTTP $API_STATUS $(api_error))" \
      "it needs Administration: read and write, on this repository only" \
      "run: scripts/mac-runner.sh token"
  fi
}

cmd_token() {
  need_repo
  cat << EOF
Create a fine-grained personal access token at
https://github.com/settings/personal-access-tokens/new
  Resource owner:    ${REPO%%/*}
  Repository access: only $REPO
  Permissions:       Administration: read and write (nothing else)
It can change this repository's settings, so it stays in this Mac's
keychain. Paste it at the prompt: it is not shown.
EOF
  security add-generic-password -U -s "$KEYCHAIN" -a "$REPO" -T /usr/bin/security -w
  check_token
  [ "$PROBLEMS" = 0 ]
}

# The runners of this repository this script registered: id, name, status,
# busy and labels, tab-separated.
our_runners() {
  api GET "/repos/$REPO/actions/runners?per_page=100" || return 1
  runner_rows
}
runner_rows() {
  printf '%s' "$API_BODY" | jq -r --arg p "$PREFIX-" '.runners[] | select(.name | startswith($p))
    | [.id, .name, .status, .busy, ([.labels[].name] | join(","))] | @tsv'
}

# Registers a runner for one job: sets REG_ID, and REG_JIT to the
# configuration that starts it. That is a secret: callers pass it to the VM
# and clear it, and it reaches no file and no log.
register() {
  local labels body
  REG_ID='' REG_JIT=''
  labels=$(printf '%s' "$2" | jq -Rc 'split(",")')
  body=$(jq -nc --arg name "$1" --argjson labels "$labels" --argjson group "$RUNNER_GROUP" \
    '{name: $name, runner_group_id: $group, labels: $labels, work_folder: "_work"}')
  api POST "/repos/$REPO/actions/runners/generate-jitconfig" "$body" || return 1
  REG_ID=$(printf '%s' "$API_BODY" | jq -er '.runner.id') || return 1
  REG_JIT=$(printf '%s' "$API_BODY" | jq -er '.encoded_jit_config') || return 1
  API_BODY=''
}

# Removes a registration: succeeds when it is gone.
deregister() {
  api DELETE "/repos/$REPO/actions/runners/$1" || [ "$API_STATUS" = 404 ]
}
# Removes the registration of a runner that waits for a job, and fails if
# the runner has one: GitHub is asked first whether it is busy.
release() {
  if api GET "/repos/$REPO/actions/runners/$1"; then
    [ "$(printf '%s' "$API_BODY" | jq -r '.busy')" = false ] || return 1
  elif [ "$API_STATUS" != 404 ]; then
    return 1
  fi
  deregister "$1"
}

# --- downloads ---------------------------------------------------------------

# fetch URL SHA256 FILE: FILE exists afterwards only if it has that checksum.
fetch() {
  local tmp=$3.part
  rm -f "$tmp"
  curl -fsSL --retry 3 --max-time 1800 -o "$tmp" "$1" || {
    rm -f "$tmp"
    return 1
  }
  if [ "$(shasum -a 256 "$tmp" | cut -d' ' -f1)" != "$2" ]; then
    rm -f "$tmp"
    echo "checksum mismatch for $1: expected $2" >&2
    return 1
  fi
  mv "$tmp" "$3"
}

install_tart() {
  local dir=$HOME_DIR/tools/tart-$TART_VERSION wrapper
  wrapper="#!/bin/sh${NL}exec \"$dir/tart.app/Contents/MacOS/tart\" \"\$@\"$NL"
  if [ -x "$dir/tart.app/Contents/MacOS/tart" ] && [ "$(cat "$HOME_DIR/bin/tart" 2> /dev/null)$NL" = "$wrapper" ]; then
    ok "Tart $TART_VERSION"
    return
  fi
  if [ ! -x "$dir/tart.app/Contents/MacOS/tart" ]; then
    rm -rf "$dir.part"
    mkdir -p "$dir.part"
    fetch "https://github.com/openai/tart/releases/download/$TART_VERSION/tart.tar.gz" "$TART_SHA256" "$dir.part/tart.tar.gz" &&
      tar -xzf "$dir.part/tart.tar.gz" -C "$dir.part" && rm "$dir.part/tart.tar.gz" || {
      bad "could not install Tart $TART_VERSION"
      return
    }
    if command -v codesign > /dev/null && ! codesign --verify --deep --strict "$dir.part/tart.app" 2> /dev/null; then
      bad "Tart $TART_VERSION has no valid code signature"
      return
    fi
    mv "$dir.part" "$dir"
  fi
  # Tart must run from inside its app bundle, which holds its entitlements.
  printf '%s' "$wrapper" > "$HOME_DIR/bin/tart"
  chmod 755 "$HOME_DIR/bin/tart"
  did "installed Tart $TART_VERSION"
}

# Softnet filters a VM's packets, and needs root to make its network
# interface: the one step that takes sudo, which this script never runs.
install_softnet() {
  local staged=$HOME_DIR/tools/softnet-$SOFTNET_VERSION/softnet
  [ "$NETWORK" = softnet ] || {
    warn "network: nat. A job can reach this Mac and its local network"
    return
  }
  if [ ! -f "$staged" ]; then
    rm -rf "$staged.dir"
    mkdir -p "$staged.dir" "$(dirname "$staged")"
    fetch "https://github.com/openai/softnet/releases/download/$SOFTNET_VERSION/softnet.tar.gz" "$SOFTNET_SHA256" "$staged.dir/softnet.tar.gz" &&
      tar -xzf "$staged.dir/softnet.tar.gz" -C "$staged.dir" softnet && mv "$staged.dir/softnet" "$staged" || {
      rm -rf "$staged.dir"
      bad "could not download Softnet $SOFTNET_VERSION"
      return
    }
    rm -rf "$staged.dir"
    did "downloaded Softnet $SOFTNET_VERSION"
  fi
  if softnet_ready; then
    ok "Softnet $SOFTNET_VERSION: $SOFTNET_BIN"
  else
    bad "Softnet $SOFTNET_VERSION is not installed as root at $SOFTNET_BIN" \
      "run this once, and after each Softnet upgrade:" \
      "  sudo mkdir -p $(dirname "$SOFTNET_BIN") && sudo install -o root -m 4755 $staged $SOFTNET_BIN"
  fi
}
softnet_ready() {
  [ -u "$SOFTNET_BIN" ] && cmp -s "$HOME_DIR/tools/softnet-$SOFTNET_VERSION/softnet" "$SOFTNET_BIN"
}

install_rustup() {
  [ "$RUSTUP" = 1 ] || return 0
  if [ "$(cat "$SHARE/rustup-init.version" 2> /dev/null)" = "$RUSTUP_VERSION" ] && [ -x "$SHARE/rustup-init" ]; then
    ok "rustup-init $RUSTUP_VERSION, installed in each VM (the image has no Rust)"
    return
  fi
  fetch "https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSION/aarch64-apple-darwin/rustup-init" "$RUSTUP_SHA256" "$SHARE/rustup-init" || {
    bad "could not download rustup-init $RUSTUP_VERSION"
    return
  }
  chmod 755 "$SHARE/rustup-init"
  echo "$RUSTUP_VERSION" > "$SHARE/rustup-init.version"
  did "downloaded rustup-init $RUSTUP_VERSION"
}

# The latest runner release: sets LATEST_RUNNER, and LATEST_RUNNER_SHA from
# the asset's digest and the release notes, which must agree.
latest_runner() {
  local json asset digest noted
  LATEST_RUNNER='' LATEST_RUNNER_SHA=''
  json=$(curl -fsSL --max-time 60 "$API/repos/actions/runner/releases/latest" 2> /dev/null) || return 1
  LATEST_RUNNER=$(printf '%s' "$json" | jq -r '.tag_name // empty | ltrimstr("v")')
  [[ $LATEST_RUNNER =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || return 1
  asset=actions-runner-osx-arm64-$LATEST_RUNNER.tar.gz
  digest=$(printf '%s' "$json" | jq -r --arg a "$asset" '.assets[] | select(.name == $a) | .digest // empty | ltrimstr("sha256:")')
  noted=$(printf '%s' "$json" | jq -r '.body // "" | capture("BEGIN SHA osx-arm64 -->(?<sum>[0-9a-f]{64})<") | .sum' 2> /dev/null || true)
  if [ -n "$digest" ] && [ -n "$noted" ] && [ "$digest" != "$noted" ]; then return 1; fi
  LATEST_RUNNER_SHA=${digest:-$noted}
  [[ $LATEST_RUNNER_SHA =~ ^[0-9a-f]{64}$ ]]
}
runner_version() { cat "$HOME_DIR/runner.version" 2> /dev/null || true; }
runner_archive() { echo "actions-runner-osx-arm64-$1.tar.gz"; }

# Downloads the latest runner beside the one in use. A VM that is starting
# still finds the previous archive; older ones are removed.
install_runner() {
  local have file keep
  have=$(runner_version)
  if ! latest_runner; then
    if [ -n "$have" ]; then
      warn "runner $have: could not read the latest release or its checksum from GitHub"
    else
      bad "could not read the latest runner release or its checksum from GitHub"
    fi
    return
  fi
  if [ "$have" = "$LATEST_RUNNER" ] && [ -f "$SHARE/$(runner_archive "$have")" ]; then
    ok "runner $have, the latest"
    return
  fi
  if [ -n "$have" ] && [ "$1" != upgrade ] && [ -f "$SHARE/$(runner_archive "$have")" ]; then
    warn "runner $have: $LATEST_RUNNER is out. Run: scripts/mac-runner.sh upgrade"
    return
  fi
  file=$(runner_archive "$LATEST_RUNNER")
  fetch "https://github.com/actions/runner/releases/download/v$LATEST_RUNNER/$file" "$LATEST_RUNNER_SHA" "$SHARE/$file" || {
    bad "could not download runner $LATEST_RUNNER"
    return
  }
  echo "$LATEST_RUNNER" > "$HOME_DIR/runner.version"
  for keep in "$SHARE"/actions-runner-osx-arm64-*.tar.gz; do
    case $keep in "$SHARE/$file" | "$SHARE/$(runner_archive "${have:-none}")") ;; *) rm -f "$keep" ;; esac
  done
  did "downloaded runner $LATEST_RUNNER${have:+ (was $have)}"
}

# --- the VM image ------------------------------------------------------------
# $HOME_DIR/image records the image VMs are cloned from: its reference by
# digest, the day it was built and the day it was pulled.

short() {
  local digest=${1##*sha256:}
  echo "${digest:0:12}"
}
image_field() { sed -n "s/^$1=//p" "$HOME_DIR/image" 2> /dev/null || true; }

# The digest and build day the registry has for $IMAGE now: sets
# REMOTE_DIGEST and REMOTE_BUILT. Tart checks what it pulls against the digest.
remote_image() {
  local host repo ref tok manifest=$HOME_DIR/manifest.part
  REMOTE_DIGEST='' REMOTE_BUILT=''
  host=${IMAGE%%/*}
  repo=${IMAGE#*/}
  case $repo in
    *@*) ref=${repo#*@} repo=${repo%@*} ;;
    *) ref=${repo##*:} repo=${repo%:*} ;;
  esac
  tok=$(curl -fsSL --max-time 60 "https://$host/token?service=$host&scope=repository:$repo:pull" 2> /dev/null | jq -r '.token // empty') || return 1
  [[ $tok =~ ^[A-Za-z0-9._~+/=-]+$ ]] || return 1
  # An anonymous token for a public image; still kept off the command line.
  # The digest is of the manifest's exact bytes, so they go to a file.
  printf 'header = "Authorization: Bearer %s"\n' "$tok" |
    curl -fsSL --config - --max-time 60 -o "$manifest" \
      -H 'Accept: application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json' \
      "https://$host/v2/$repo/manifests/$ref" 2> /dev/null || return 1
  REMOTE_DIGEST=sha256:$(shasum -a 256 "$manifest" | cut -d' ' -f1)
  REMOTE_BUILT=$(jq -r '.annotations["org.cirruslabs.tart.upload-time"] // "" | .[0:10]' "$manifest" 2> /dev/null || true)
  rm -f "$manifest"
  case $ref in sha256:*) [ "$ref" = "$REMOTE_DIGEST" ] || return 1 ;; esac
}

install_image() {
  local have want old
  have=$(image_field ref)
  if [ -n "$have" ] && [ "$(image_field source)" = "$IMAGE" ] && [ "$1" != upgrade ]; then
    ok "VM image $(short "$have"), built $(image_field built)"
    return
  fi
  if ! remote_image; then
    if [ -n "$have" ]; then warn "VM image: could not read $IMAGE from its registry"; else bad "could not read $IMAGE from its registry"; fi
    return
  fi
  want=${IMAGE%[:@]*}
  want=${want%@sha256}@$REMOTE_DIGEST
  if [ "$have" = "$want" ]; then
    ok "VM image $(short "$REMOTE_DIGEST"), built ${REMOTE_BUILT:-?}, the latest"
    return
  fi
  if [ "$(free_gb)" -lt 60 ]; then
    bad "$(free_gb) GB free: pulling the VM image needs 60"
    return
  fi
  say "pulling $want (about 25 GB) ..."
  tart pull "$want" || {
    bad "could not pull $want"
    return
  }
  old=$have
  printf 'source=%s\nref=%s\nbuilt=%s\npulled=%s\n' "$IMAGE" "$want" "$REMOTE_BUILT" "$(today)" > "$HOME_DIR/image"
  # Clones are whole copies, so a VM made from the old image is not touched.
  [ -z "$old" ] || tart delete "$old" > /dev/null 2>&1 || true
  did "pulled VM image $(short "$REMOTE_DIGEST"), built ${REMOTE_BUILT:-?}"
}

# --- slots -------------------------------------------------------------------
# A slot is one VM at a time. $HOME_DIR/slots/<n>/ holds what its loop is
# doing, one small file per fact.

slot_get() { cat "$HOME_DIR/slots/$1/$2" 2> /dev/null || true; }
slot_set() {
  mkdir -p "$HOME_DIR/slots/$1"
  printf '%s\n' "$3" > "$HOME_DIR/slots/$1/$2"
}
slot_pid() {
  local pid=''
  pid=$(slot_get "$1" pid)
  # A process id left by a crash may belong to something else by now.
  [ -n "$pid" ] || return 1
  case $(ps -ww -p "$pid" -o command= 2> /dev/null || true) in
    *"mac-runner.sh serve $1"* | *"mac-runner.sh $1-job"*) echo "$pid" ;;
    *) return 1 ;;
  esac
}
our_vms() {
  tart list --source local --format json 2> /dev/null |
    jq -r --arg p "$PREFIX-$1" '.[] | select(.Name | startswith($p)) | [.Name, .State] | @tsv' 2> /dev/null || true
}

# Deletes what an earlier loop of this slot left: VMs and registrations.
reap() {
  local name id rest
  our_vms "$1-" | while IFS=$'\t' read -r name rest; do
    tart stop "$name" > /dev/null 2>&1 || true
    if tart delete "$name" > /dev/null 2>&1; then log "deleted the leftover VM $name"; fi
  done || true
  our_runners 2> /dev/null | while IFS=$'\t' read -r id name rest; do
    case $name in
      "$PREFIX-$1-"*) if deregister "$id"; then log "removed the leftover registration $name"; fi ;;
    esac
  done || true
}

# Whether the runner in this slot's VM has taken its job and not finished it.
job_running() {
  job_seen "$1" && ! grep -q ' completed with result: ' "$HOME_DIR/slots/$1/output" 2> /dev/null
}
job_seen() { grep -q ': Running job: ' "$HOME_DIR/slots/$1/output" 2> /dev/null; }
last_job() {
  local out=$HOME_DIR/slots/$1/output line
  line=$(grep ' completed with result: ' "$out" 2> /dev/null | tail -n 1) ||
    line=$(grep ': Running job: ' "$out" 2> /dev/null | tail -n 1) || return 0
  printf '%s\n' "$line"
}

# What runs in the VM, as its user. The runner's configuration arrives on
# standard input and is handed over in the environment, so on the Mac it is
# in no file and on no command line. Inside the VM the runner writes it to
# its own directory, where the one job it is good for can read it.
GUEST=$(
  cat << 'EOF'
set -eu
IFS= read -r jit
share="/Volumes/My Shared Files/share"
tries=0
until [ -f "$share/$1" ]; do
  tries=$((tries + 1))
  [ "$tries" -lt 30 ] || { echo "mac-runner: the shared directory is not mounted" >&2; exit 1; }
  sleep 2
done
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
if [ "$2" = 1 ]; then
  cp "$share/rustup-init" /tmp/rustup-init
  /tmp/rustup-init -y --no-modify-path --default-toolchain none > /dev/null
fi
rm -rf "$HOME/mac-runner"
mkdir "$HOME/mac-runner"
cd "$HOME/mac-runner"
tar -xzf "$share/$1"
export ACTIONS_RUNNER_INPUT_JITCONFIG="$jit"
unset jit
exec ./run.sh
EOF
)

CUR_SLOT='' CUR_VM='' CUR_RUNNER='' RUN_PID='' EXEC_PID=''

# Stops and deletes the slot's VM and removes its registration.
teardown() {
  [ -z "$EXEC_PID" ] || kill "$EXEC_PID" 2> /dev/null || true
  if [ -n "$CUR_VM" ]; then
    # A VM that has not started yet cannot be stopped: end `tart run` itself.
    tart stop --timeout 20 "$CUR_VM" > /dev/null 2>&1 || [ -z "$RUN_PID" ] || kill "$RUN_PID" 2> /dev/null || true
    [ -z "$RUN_PID" ] || wait "$RUN_PID" 2> /dev/null || true
    tart delete "$CUR_VM" > /dev/null 2>&1 || log "could not delete the VM $CUR_VM"
  fi
  [ -z "$CUR_RUNNER" ] || deregister "$CUR_RUNNER" || log "could not remove the registration of $CUR_VM"
  [ -z "$CUR_SLOT" ] || rm -f "$HOME_DIR/slots/$CUR_SLOT/vm" "$HOME_DIR/slots/$CUR_SLOT/runner"
  CUR_VM='' CUR_RUNNER='' RUN_PID='' EXEC_PID=''
}

# What a VM is started from. When it changes (an upgrade, new settings), a
# VM that waits for a job is replaced; one that runs a job finishes first.
fingerprint() {
  cat "$HOME_DIR/runner.version" "$HOME_DIR/image" "$CONFIG" 2> /dev/null | cksum
  cksum < "$HOME_DIR/bin/mac-runner.sh" 2> /dev/null || true
}
# Whether this slot's loop should end: the service is stopping, or the
# slot is being reloaded or removed.
leaving() { [ -e "$HOME_DIR/stopping" ] || [ -e "$HOME_DIR/slots/$1/stop" ]; }

# One VM, one runner, one job. cycle SLOT LABELS WAIT: WAIT is how many
# seconds to wait for a job before giving up, or 0 to wait for as long as
# the service runs. Sets OUTCOME to job, idle (no job came, or the VM was
# asked to restart) or failed.
cycle() {
  local slot=$1 labels=$2 wait_for=$3 name image version archive started announced='' line print refused=''
  local out=$HOME_DIR/slots/$slot/output
  local -a net
  OUTCOME=failed
  CUR_SLOT=$slot
  mkdir -p "$HOME_DIR/slots/$slot"
  : > "$out"
  reap "$slot"
  print=$(fingerprint)
  image=$(image_field ref)
  version=$(runner_version)
  archive=$(runner_archive "$version")
  [ -n "$image" ] && [ -f "$SHARE/$archive" ] || {
    log "no VM image or no runner: run scripts/mac-runner.sh setup"
    return
  }
  if [ "$(free_gb)" -lt "$MIN_FREE_GB" ]; then
    log "$(free_gb) GB free, under the $MIN_FREE_GB GB a VM is started with"
    return
  fi
  net=()
  if [ "$NETWORK" = softnet ]; then
    softnet_ready || {
      log "Softnet is not installed as root: run scripts/mac-runner.sh setup"
      return
    }
    net=(--net-softnet)
    # Softnet lets a VM reach the Mac itself, its gateway: allow only DNS.
    [ "$HOST_BLOCK" = 0 ] || net=(--net-softnet "--net-softnet-block=out @host"
      "--net-softnet-allow=out proto udp @host port 53,out proto tcp @host port 53")
  fi

  name=$PREFIX-$slot-$(now)
  slot_set "$slot" state "starting $name"
  log "cloning $name from image $(short "$image")"
  CUR_VM=$name
  tart clone "$image" "$name" && tart set "$name" --cpu "$VM_CPU" --memory "$VM_MEMORY" || {
    log "could not clone the VM"
    return
  }
  slot_set "$slot" vm "$name"
  tart run --no-graphics --no-audio --no-clipboard ${net[@]+"${net[@]}"} "--dir=share:$SHARE:ro" "$name" >> "$out" 2>&1 &
  RUN_PID=$!
  started=$(now)
  until tart exec "$name" true > /dev/null 2>&1; do
    if ! kill -0 "$RUN_PID" 2> /dev/null || [ $(($(now) - started)) -ge "$BOOT_TIMEOUT" ]; then
      log "the VM did not start: $(tail -n 3 "$out" | tr '\n' ' ')"
      return
    fi
    sleep "$POLL"
  done

  # Registered only once the VM is up, so a failed start leaves nothing on GitHub.
  register "$name" "$labels" || {
    log "GitHub did not register the runner (HTTP $API_STATUS $(api_error))"
    return
  }
  CUR_RUNNER=$REG_ID
  slot_set "$slot" runner "$CUR_RUNNER"
  printf '%s\n' "$REG_JIT" | tart exec -i "$name" /bin/bash -c "$GUEST" bash "$archive" "$RUSTUP" >> "$out" 2>&1 &
  EXEC_PID=$!
  REG_JIT=''
  slot_set "$slot" state "waiting for a job as $name"
  log "registered $name for one job, labels $labels, runner $version"

  started=$(now)
  while kill -0 "$EXEC_PID" 2> /dev/null && kill -0 "$RUN_PID" 2> /dev/null; do
    if job_seen "$slot"; then
      if [ -z "$announced" ]; then
        announced=1
        line=$(grep ': Running job: ' "$out" | tail -n 1)
        slot_set "$slot" state "running ${line#*: Running job: }"
        log "running job: ${line#*: Running job: }"
      fi
    else
      # No job yet. Leave when asked to, or after waiting long enough, but
      # only once GitHub has removed the registration: it refuses if a job
      # arrived in the meantime, and the job then runs.
      if leaving "$slot" || [ "$(fingerprint)" != "$print" ] ||
        { [ "$wait_for" -gt 0 ] && [ $(($(now) - started)) -ge "$wait_for" ]; } ||
        [ $(($(now) - started)) -ge "$MAX_IDLE" ]; then
        if release "$CUR_RUNNER"; then
          CUR_RUNNER=''
          OUTCOME=idle
          log "no job: removed $name"
          return
        elif [ "$refused" != "$API_STATUS" ]; then
          refused=$API_STATUS
          if [ "$API_STATUS" = 200 ]; then
            log "$name has a job by now: it runs"
          else
            log "GitHub did not remove $name (HTTP $API_STATUS $(api_error)): still waiting"
          fi
        fi
      fi
    fi
    sleep "$POLL"
  done
  if job_running "$slot"; then
    line=$(last_job "$slot")
    slot_set "$slot" last "$line (cut off)"
    log "the VM or the connection to it was lost during the job: ${line#*: Running job: }"
  elif job_seen "$slot"; then
    OUTCOME=job
    line=$(last_job "$slot")
    slot_set "$slot" last "$line"
    log "${line#*Z: }"
  else
    log "the runner stopped before a job: $(tail -n 3 "$out" | tr '\n' ' ')"
  fi
}

# Takes the slot, or fails if a live process has it.
lock_slot() {
  local pid
  pid=$(slot_pid "$1") && [ "$pid" != $$ ] && return 1
  slot_set "$1" pid $$
}

# What launchd runs: one VM after another in this slot, for as long as the
# service is started. Exits 0, which launchd does not restart, only on stop.
cmd_serve() {
  local slot=${1:-}
  [[ $slot =~ ^[12]$ ]] || usage
  need_repo
  host_facts
  default_sizes
  local self
  lock_slot "$slot" || die "slot $slot is already running"
  trap 'teardown; rm -f "$HOME_DIR/slots/$slot/pid"; exit 0' TERM INT HUP
  rm -f "$HOME_DIR/slots/$slot/stop"
  self=$(cksum < "$0")
  # The Mac must not sleep while a VM waits for a job.
  if [ -z "${MAC_RUNNER_AWAKE:-}" ] && command -v caffeinate > /dev/null; then
    caffeinate -i -w $$ &
    export MAC_RUNNER_AWAKE=1
  fi
  log "slot $slot started for $REPO"
  while ! leaving "$slot"; do
    # An upgraded script takes over between VMs, never during one.
    if [ "$(cksum < "$0")" != "$self" ]; then
      log "slot $slot restarts on the upgraded script"
      exec /bin/bash "$0" serve "$slot"
    fi
    load_settings
    default_sizes
    cycle "$slot" "$LABELS" 0
    teardown
    slot_set "$slot" state "between VMs"
    if [ "$OUTCOME" = failed ] && ! leaving "$slot"; then sleep "$FAIL_SLEEP"; fi
  done
  slot_set "$slot" state stopped
  rm -f "$HOME_DIR/slots/$slot/pid"
  log "slot $slot stopped"
}

# --- the service -------------------------------------------------------------

domain() { echo "gui/$(id -u)"; }
enabled() { [ -e "$HOME_DIR/enabled" ]; }
slots() { seq 1 "$VMS"; }

plist() {
  cat << EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$AGENT.$1</string>
  <key>ProgramArguments</key>
  <array><string>/bin/bash</string><string>$HOME_DIR/bin/mac-runner.sh</string><string>serve</string><string>$1</string></array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>MAC_RUNNER_HOME</key><string>$HOME_DIR</string>
    <key>MAC_RUNNER_SOFTNET_BIN</key><string>$SOFTNET_BIN</string>
    <key>PATH</key><string>/usr/bin:/bin:/usr/sbin:/sbin</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>ThrottleInterval</key><integer>30</integer>
  <key>ExitTimeOut</key><integer>150</integer>
  <key>StandardOutPath</key><string>$HOME_DIR/logs/slot-$1.log</string>
  <key>StandardErrorPath</key><string>$HOME_DIR/logs/slot-$1.log</string>
</dict>
</plist>
EOF
}

# Ends a slot's loop without cutting a job short: the loop leaves once its
# VM has no job, and only then is its agent unloaded.
drain() {
  local said=''
  slot_pid "$1" > /dev/null || return 0
  touch "$HOME_DIR/slots/$1/stop"
  while slot_pid "$1" > /dev/null; do
    [ -n "$said" ] || say "slot $1: waiting for its VM to finish (a running job is not interrupted) ..."
    said=1
    sleep "$POLL"
  done
}

# Writes and loads the launchd agent of each slot, and unloads those of
# slots that are no longer wanted.
install_agents() {
  local slot file want
  mkdir -p "$AGENTS_DIR" "$HOME_DIR/logs"
  for slot in 1 2; do
    file=$AGENTS_DIR/$AGENT.$slot.plist
    if [ "$slot" -gt "$VMS" ]; then
      [ ! -e "$file" ] || {
        drain "$slot"
        launchctl bootout "$(domain)/$AGENT.$slot" 2> /dev/null || true
        rm -f "$file"
        reap "$slot" > /dev/null
        did "removed slot $slot"
      }
      continue
    fi
    want=$(plist "$slot")
    if [ "$(cat "$file" 2> /dev/null)" = "$want" ] && launchctl print "$(domain)/$AGENT.$slot" > /dev/null 2>&1; then
      if slot_pid "$slot" > /dev/null; then
        ok "slot $slot: running under launchd"
      elif launchctl kickstart "$(domain)/$AGENT.$slot"; then
        # Loaded, but its loop left on an earlier stop: launchd does not
        # restart a loop that left on purpose.
        did "restarted slot $slot"
      else
        bad "launchd did not start slot $slot"
      fi
      continue
    fi
    drain "$slot"
    launchctl bootout "$(domain)/$AGENT.$slot" 2> /dev/null || true
    printf '%s\n' "$want" > "$file"
    if launchctl bootstrap "$(domain)" "$file"; then
      did "loaded slot $slot in launchd"
    else
      bad "launchd did not load $file" "log in to this Mac's desktop as $(id -un): a VM needs the login session"
    fi
  done
}

remove_agents() {
  local slot
  for slot in 1 2; do
    launchctl bootout "$(domain)/$AGENT.$slot" 2> /dev/null || true
    rm -f "$AGENTS_DIR/$AGENT.$slot.plist"
  done
}

# The service runs this copy, not the checkout, so that checking out another
# branch changes nothing that runs.
install_script() {
  if cmp -s "$0" "$HOME_DIR/bin/mac-runner.sh"; then
    ok "script: $HOME_DIR/bin/mac-runner.sh"
  else
    cp "$0" "$HOME_DIR/bin/mac-runner.sh.part"
    chmod 755 "$HOME_DIR/bin/mac-runner.sh.part"
    mv "$HOME_DIR/bin/mac-runner.sh.part" "$HOME_DIR/bin/mac-runner.sh"
    did "installed this script to $HOME_DIR/bin/mac-runner.sh"
  fi
}

# Everything setup and upgrade share. $1 is setup or upgrade.
install_all() {
  need_repo
  host_facts
  default_sizes
  printf '%s%s for %s%s\n' "$BOLD" "$1" "$REPO" "$RESET"
  check_host
  if [ "$PROBLEMS" != 0 ]; then return; fi
  case $HOME_DIR$SOFTNET_BIN in *[\&\<\>\"]*) die "MAC_RUNNER_HOME and MAC_RUNNER_SOFTNET_BIN cannot contain & < > or quotes" ;; esac
  mkdir -p "$HOME_DIR/bin" "$HOME_DIR/tools" "$HOME_DIR/slots" "$HOME_DIR/logs" "$SHARE" "$TART_HOME"
  chmod 700 "$HOME_DIR"
  ok "macOS $OS_VERSION, $((MEM_MB / 1024)) GB, $CPUS cores: $VMS VM(s) with $VM_CPU CPUs and $VM_MEMORY MB each"
  save_settings
  install_script
  check_token
  install_tart
  install_softnet
  install_rustup
  install_runner "$1"
  if command -v tart > /dev/null; then install_image "$1"; fi
}

finish() {
  if [ "$PROBLEMS" != 0 ]; then
    printf '\n%s%d problem(s).%s Fix them and run %s again.\n' "$RED" "$PROBLEMS" "$RESET" "$1" >&2
    exit 1
  fi
  if [ "$CHANGED" = 0 ]; then printf '\nNothing to change.\n'; else printf '\n%d change(s) made.\n' "$CHANGED"; fi
}

cmd_setup() {
  install_all setup
  if [ "$PROBLEMS" = 0 ] && enabled; then install_agents; fi
  finish setup
  enabled || say "the service is stopped. Try one job: scripts/mac-runner.sh test-job"
}

# The new runner and image are used by the next VM of each slot. A VM that
# waits for a job is restarted now; one that runs a job finishes it first.
cmd_upgrade() {
  install_all upgrade
  if [ "$PROBLEMS" = 0 ] && enabled; then
    install_agents
    say "a VM that waits for a job restarts on what changed; one that runs a job finishes it first"
  fi
  finish upgrade
}

ready() {
  need_repo
  host_facts
  default_sizes
  [ -f "$CONFIG" ] && [ -n "$(image_field ref)" ] && [ -n "$(runner_version)" ] && command -v tart > /dev/null ||
    die "setup is not complete" "run: scripts/mac-runner.sh setup"
  [ "$NETWORK" != softnet ] || softnet_ready ||
    die "Softnet is not installed as root" "run: scripts/mac-runner.sh setup"
  token > /dev/null || die "no GitHub token for $REPO in the keychain" "run: scripts/mac-runner.sh token"
}

cmd_start() {
  ready
  slot_pid test > /dev/null && die "a test-job is running: wait for it, or stop it with Ctrl-C"
  reap test > /dev/null
  rm -f "$HOME_DIR/stopping"
  touch "$HOME_DIR/enabled"
  install_agents
  finish start
  say "started $VMS slot(s) for $REPO, labels $LABELS. Logs: $HOME_DIR/logs"
}

cmd_stop() {
  local slot pid waited='' left runners
  need_repo
  host_facts
  default_sizes
  [ -d "$HOME_DIR" ] || die "nothing is set up in $HOME_DIR"
  if [ "${1:-}" != --now ]; then
    # Interrupted, the service goes on as it was.
    trap 'rm -f "$HOME_DIR/stopping"; exit 130' INT TERM HUP
    touch "$HOME_DIR/stopping"
    for slot in 1 2; do
      while slot_pid "$slot" > /dev/null; do
        [ -n "$waited" ] || say "waiting for the VMs to finish (a running job is not interrupted; --now does not wait) ..."
        waited=1
        sleep "$POLL"
      done
    done
    trap - INT TERM HUP
  fi
  remove_agents
  for slot in 1 2; do
    # launchd has signalled the loop; this covers one it did not start.
    if pid=$(slot_pid "$slot"); then kill "$pid" 2> /dev/null || true; fi
    while slot_pid "$slot" > /dev/null; do sleep 1; done
    reap "$slot" > /dev/null
  done
  slot_pid test > /dev/null || reap test > /dev/null
  rm -f "$HOME_DIR/enabled" "$HOME_DIR/stopping"
  left=$(our_vms "")
  if [ -n "$left" ]; then
    die "stopped, but these VMs could not be deleted:" "$left"
  elif ! runners=$(our_runners); then
    warn "stopped: no VM, nothing in launchd. GitHub did not answer, so a registration may be left: run status"
  elif [ -n "$runners" ]; then
    warn "stopped: no VM, nothing in launchd, but GitHub still lists: $(printf '%s' "$runners" | cut -f2 | tr '\n' ' ')"
  else
    ok "stopped: no VM, no registered runner, nothing in launchd"
  fi
}

# The trial: one runner for one job, in the foreground, then nothing left.
cmd_test_job() {
  local labels='' minutes=20 wait_for
  while [ $# -gt 0 ]; do
    case $1 in
      --labels | --wait)
        [ $# -ge 2 ] || usage
        if [ "$1" = --labels ]; then labels=$2; else minutes=$2; fi
        shift 2
        ;;
      *) usage ;;
    esac
  done
  ready
  labels=${labels:-$LABELS}
  valid_setting LABELS "$labels" || die "--labels takes names separated by commas"
  [[ $minutes =~ ^[1-9][0-9]*$ ]] || die "--wait takes a number of minutes"
  wait_for=$((minutes * MINUTE))
  enabled && die "the service is started, and Apple allows two macOS VMs" "run: scripts/mac-runner.sh stop"
  lock_slot test || die "another test-job is running"
  trap 'teardown; rm -f "$HOME_DIR/slots/test/pid"; exit 130' TERM INT HUP
  printf '%sOne job for %s%s: labels %s, waiting up to %d minute(s)\n' "$BOLD" "$REPO" "$RESET" "$labels" "$minutes"
  cycle test "$labels" "$wait_for"
  teardown
  rm -f "$HOME_DIR/slots/test/pid"
  case $OUTCOME in
    job)
      ok "a job ran here: $(slot_get test last | sed 's/^.*Z: //')"
      say "the VM is deleted and the runner is gone from GitHub"
      ;;
    idle)
      warn "no job arrived in $minutes minute(s); the VM and the runner are removed"
      say "if a job with these labels was queued all that time, GitHub does not send it here:"
      say "use a label of your own (scripts/README.md)"
      exit 3
      ;;
    *) die "the VM or the runner failed: see the lines above and $HOME_DIR/slots/test/output" ;;
  esac
}

# --- status ------------------------------------------------------------------

days_since() {
  local start
  start=$(date -j -f %Y-%m-%d "$1" +%s 2> /dev/null || date -d "$1" +%s 2> /dev/null) || return 0
  echo "$((($(now) - start) / 86400)) days"
}

cmd_status() {
  local slot have vms runners policy line id name state busy labels built
  need_repo
  host_facts
  default_sizes
  printf '%s%s%s\n' "$BOLD" "$REPO" "$RESET"
  say "Mac       macOS $OS_VERSION, $((MEM_MB / 1024)) GB, $CPUS cores: $VMS VM(s), $VM_CPU CPUs and $VM_MEMORY MB each"
  say "disk      $(free_gb) GB free (a VM starts with $MIN_FREE_GB or more)"
  if enabled; then say "service   started, labels $LABELS"; else say "service   stopped"; fi
  case $NETWORK in
    softnet) if softnet_ready; then say "network   Softnet $SOFTNET_VERSION: no local network$([ "$HOST_BLOCK" = 0 ] || echo ', and only DNS on this Mac')"; else warn "network   Softnet is not installed as root: run setup"; fi ;;
    *) warn "network   nat: a job can reach this Mac and its local network" ;;
  esac

  have=$(runner_version)
  if latest_runner; then
    if [ "$have" = "$LATEST_RUNNER" ]; then say "runner    $have, the latest"; else warn "runner    ${have:-none}; latest $LATEST_RUNNER: run upgrade"; fi
  else
    say "runner    ${have:-none} (the latest is unknown: GitHub did not answer)"
  fi

  have=$(image_field ref)
  built=$(image_field built)
  if [ -z "$have" ]; then
    warn "image     none: run setup"
  else
    line="$(short "$have") of $IMAGE, built ${built:-?}${built:+ ($(days_since "$built"))}, pulled $(image_field pulled)"
    if ! remote_image; then
      say "image     $line (the latest is unknown)"
    elif [ "${have##*@}" = "$REMOTE_DIGEST" ]; then
      say "image     $line, the latest"
    else
      warn "image     $line; a newer one was built ${REMOTE_BUILT:-?}: run upgrade"
    fi
  fi

  if ! token > /dev/null; then
    warn "GitHub    no token in the keychain: run token"
  elif ! api GET "/repos/$REPO/actions/runners?per_page=100"; then
    warn "GitHub    did not answer (HTTP $API_STATUS $(api_error))"
  else
    runners=$(runner_rows)
    if [ -z "$runners" ]; then say "GitHub    no runner registered"; fi
    while IFS=$'\t' read -r id name state busy labels; do
      [ -n "$id" ] || continue
      say "GitHub    $name: $state, $([ "$busy" = true ] && echo busy || echo idle), labels $labels"
    done << EOF
$runners
EOF
    if api GET "/repos/$REPO/actions/permissions/fork-pr-contributor-approval"; then
      policy=$(printf '%s' "$API_BODY" | jq -r '.approval_policy // "unknown"')
      if [ "$policy" = all_external_contributors ]; then
        say "forks     pull requests from outside contributors wait for approval"
      else
        warn "forks     approval policy is $policy: set \"Require approval for all external contributors\""
      fi
    fi
  fi

  vms=$(our_vms "")
  for slot in $(slots) test; do
    [ -d "$HOME_DIR/slots/$slot" ] || continue
    name=$(slot_get "$slot" vm)
    if slot_pid "$slot" > /dev/null; then
      state=$(slot_get "$slot" state)
      case $vms in *"$name${TAB}running"*) ;; *) [ -z "$name" ] || state="$state (VM not running yet)" ;; esac
    elif enabled && [ "$slot" != test ]; then
      state="not running, though the service is started: run start"
    else
      state="not running"
    fi
    say "$(printf '%-9s' "slot $slot") $state"
    line=$(slot_get "$slot" last)
    [ -z "$line" ] || say "          last job: ${line#*Z: } (${line%%Z: *}Z)"
  done
  # VMs no slot accounts for.
  printf '%s\n' "$vms" | while IFS=$'\t' read -r name state; do
    [ -n "$name" ] || continue
    case " $(slot_get 1 vm) $(slot_get 2 vm) $(slot_get test vm) " in *" $name "*) ;; *) warn "VM        $name ($state) belongs to no slot: the next start deletes it" ;; esac
  done
}

cmd_uninstall() {
  local answer
  need_repo
  if [ "${1:-}" != --yes ]; then
    printf 'Remove the service, every VM and image, %s and the GitHub token from the keychain? [y/N] ' "$HOME_DIR"
    read -r answer || answer=''
    [ "$answer" = y ] || exit 1
  fi
  # Only a directory setup made is removed.
  [ -f "$CONFIG" ] && [ -f "$HOME_DIR/bin/mac-runner.sh" ] && [ -d "$TART_HOME" ] &&
    [ "$(cd "$HOME_DIR" && pwd -P)" != "$(cd "$HOME" && pwd -P)" ] && [ "$(cd "$HOME_DIR" && pwd -P)" != / ] ||
    die "$HOME_DIR is not a directory this script set up: nothing removed"
  (cmd_stop --now) || true
  security delete-generic-password -s "$KEYCHAIN" -a "$REPO" > /dev/null 2>&1 || true
  rm -rf "$HOME_DIR"
  ok "removed $HOME_DIR and the token"
  [ ! -e "$SOFTNET_BIN" ] || say "Softnet stays, as it took sudo to install: sudo rm $SOFTNET_BIN"
  say "also delete the token at https://github.com/settings/personal-access-tokens"
}

# --- main --------------------------------------------------------------------

[ $# -ge 1 ] || usage
COMMAND=$1
shift
load_settings
case $COMMAND in
  token) cmd_token ;;
  setup) cmd_setup ;;
  status) cmd_status ;;
  upgrade) cmd_upgrade ;;
  test-job) cmd_test_job "$@" ;;
  start) cmd_start ;;
  stop) cmd_stop "$@" ;;
  uninstall) cmd_uninstall "$@" ;;
  serve) cmd_serve "$@" ;;
  *) usage ;;
esac
