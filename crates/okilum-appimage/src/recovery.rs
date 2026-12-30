//! Durable AppImage apply state, external launcher recovery, and interrupted-update rollback (#3309).
use crate::launch_notice::{Refusal, UPDATE_REFUSED_ENV};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const RESTORE_FLAG: &str = "--restore-previous-update";
pub const ROLLED_BACK_ENV: &str = "OKILUM_APPIMAGE_ROLLED_BACK";
const LAUNCHER_HEADER: &str = "#!/bin/sh\n# Okilum managed AppImage launcher v2\n";
/// Header of the launcher written by builds before #3910 (≤ 8597). It is
/// ours too: refusing it as foreign left that launcher in place forever, so
/// every start after such an update mounted the AppImage and never used the
/// unpacked tree (#4018). Same length as [`LAUNCHER_HEADER`].
const LEGACY_LAUNCHER_HEADER: &str = "#!/bin/sh\n# Okilum managed AppImage launcher v1\n";
const RECOVERY_NOTICE_TITLE: &str = "Okilum update did not open";

/// POSIX `/bin/sh` helpers shared by `APPLY` and `okilum-launch` so apply-state
/// parsing, `/proc` PID-reuse checks, descendant cleanup, and live-probe
/// recovery dialogs follow one contract.
#[macro_export]
#[doc(hidden)]
macro_rules! posix_recovery_helpers {
    () => {
        r#"
proc_stat_info() {
    _ps_raw=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
    _ps_rest=${_ps_raw##*)}
    (
        set -- $_ps_rest
        test "$#" -ge 20 || exit 1
        _ps_state=$1
        shift 19
        printf '%s %s\n' "$_ps_state" "$1"
    )
}
child_alive() {
    test -n "$1" && test "$1" -gt 0 2>/dev/null || return 1
    kill -0 "$1" 2>/dev/null || return 1
    if _ca_info=$(proc_stat_info "$1"); then
        _ca_state=${_ca_info%% *}
        _ca_start=${_ca_info#* }
        case $_ca_state in
            Z|X) return 1 ;;
        esac
        if test "$2" != 0 && test "$_ca_start" != "$2"; then
            return 1
        fi
    else
        # Ended in the meantime, or /proc cannot tell.
        kill -0 "$1" 2>/dev/null || return 1
    fi
    return 0
}
descendants_of() {
    (
        _do_queue=$1
        _do_found=""
        while test -n "$_do_queue"; do
            _do_next=""
            for _do_p in $_do_queue; do
                for _do_f in /proc/[0-9]*/stat; do
                    test -r "$_do_f" || continue
                    _do_raw=$(cat "$_do_f" 2>/dev/null) || continue
                    _do_cpid=${_do_f#/proc/}; _do_cpid=${_do_cpid%/stat}
                    _do_rest=${_do_raw##*)}
                    set -- $_do_rest
                    test "$#" -ge 20 || continue
                    if test "$2" = "$_do_p" && test "$1" != Z && test "$1" != X; then
                        _do_found="$_do_cpid:${20}
$_do_found"
                        _do_next="$_do_next $_do_cpid"
                    fi
                done
            done
            _do_queue=$_do_next
        done
        printf '%s' "$_do_found"
    )
}
stop_probe_tree() {
    _sp_pid=$1; _sp_start=$2
    child_alive "$_sp_pid" "$_sp_start" || return 0
    _sp_desc=$(descendants_of "$_sp_pid")
    for _sp_entry in $_sp_desc; do
        _sp_dp=${_sp_entry%%:*}; _sp_ds=${_sp_entry#*:}
        if child_alive "$_sp_dp" "$_sp_ds"; then
            kill -TERM "$_sp_dp" 2>/dev/null || :
        fi
    done
    if child_alive "$_sp_pid" "$_sp_start"; then
        kill -TERM "$_sp_pid" 2>/dev/null || :
    fi
    _sp_n=0
    while child_alive "$_sp_pid" "$_sp_start" && test "$_sp_n" -lt 50; do
        _sp_n=$((_sp_n + 1))
        sleep 0.1
    done
    for _sp_entry in $_sp_desc; do
        _sp_dp=${_sp_entry%%:*}; _sp_ds=${_sp_entry#*:}
        if child_alive "$_sp_dp" "$_sp_ds"; then
            kill -KILL "$_sp_dp" 2>/dev/null || :
        fi
    done
    if child_alive "$_sp_pid" "$_sp_start"; then
        kill -KILL "$_sp_pid" 2>/dev/null || :
    fi
    _sp_n=0
    while child_alive "$_sp_pid" "$_sp_start" && test "$_sp_n" -lt 20; do
        _sp_n=$((_sp_n + 1))
        sleep 0.1
    done
}
is_owned_regular_file() {
    test ! -L "$1" && test -f "$1" || return 1
    test -O "$1" || return 1
    _ir_meta=$(stat -c '%h' "$1" 2>/dev/null) || return 1
    test "$_ir_meta" = 1
}
is_owned_regular_0600() {
    test ! -L "$1" && test -f "$1" || return 1
    _ir_uid=$(id -u)
    _ir_meta=$(stat -c '%u %h %a' "$1" 2>/dev/null) || return 1
    test "$_ir_meta" = "$_ir_uid 1 600"
}
is_owned_stage_dir() {
    test ! -L "$1" && test -d "$1" || return 1
    _is_name=${1##*/}
    case $_is_name in
        .okilum-update-*) ;;
        *) return 1 ;;
    esac
    _is_uid=$(id -u)
    _is_meta=$(stat -c '%u %a' "$1" 2>/dev/null) || return 1
    test "$_is_meta" = "$_is_uid 700"
}
is_bound_stage() {
    is_owned_stage_dir "$1" && is_owned_regular_0600 "$1/target.json" || return 1
    _bs_sha=$(printf '%s' "$2" | sha256sum) || return 1
    _bs_sha=${_bs_sha%% *}
    case ${1##*/} in
        ".okilum-update-$_bs_sha-"?*) ;;
        *) return 1 ;;
    esac
    _bs_b64=$(printf '%s' "$2" | base64 -w0) || return 1
    _bs_binding=$(cat -- "$1/target.json") || return 1
    test "$_bs_binding" = "$(printf '{"schema":1,"name_b64":"%s","name_sha256":"%s"}' "$_bs_b64" "$_bs_sha")"
}
is_hex64() {
    case $1 in
        *[!0-9a-f]*) return 1 ;;
        *) test "${#1}" -eq 64 ;;
    esac
}
is_uint() {
    case $1 in
        ""|*[!0-9]*) return 1 ;;
        *) return 0 ;;
    esac
}
# A build number as every writer prints it, so equal text means equal builds.
is_build_sh() {
    case $1 in
        0) return 0 ;;
        0*) return 1 ;;
    esac
    is_uint "$1" && test "${#1}" -le 19
}
# Prints the build that receipt $2 of stage $1 names: one number, or in
# previous-build-record a build and the four numbers of a file identity.
# Anything else is malformed and counts as absent, and so does a file that is
# not ours alone. The Rust twin is `receipt_build`.
receipt_build_sh() (
    case $2 in
        # okilum-beta-deliver writes this one without mode 0600.
        expected-build) is_owned_regular_file "$1/$2" || exit 1 ;;
        *) is_owned_regular_0600 "$1/$2" || exit 1 ;;
    esac
    _rb_name=$2
    _rb_text=$(cat -- "$1/$2" 2>/dev/null) || exit 1
    set -f
    set -- $_rb_text
    test "$_rb_name" = previous-build-record || set -- "$@" 0 0 0 0
    test "$#" -eq 5 && is_build_sh "$1" && test "$1" != 0 &&
        is_uint "$2" && is_uint "${3#-}" && is_uint "$4" && is_uint "$5" || exit 1
    printf '%s\n' "$1"
)
read_apply_state_sh() {
    _ra_file=$1
    is_owned_regular_0600 "$_ra_file" || return 1
    as_version=""; as_stage=""; as_new_sha=""; as_old_sha=""
    as_phase=""; as_pid=""; as_start=""
    while IFS='=' read -r _ra_k _ra_v || test -n "$_ra_k"; do
        case $_ra_k in
            version) as_version=$_ra_v ;;
            stage) as_stage=$_ra_v ;;
            new_sha256) as_new_sha=$_ra_v ;;
            old_sha256) as_old_sha=$_ra_v ;;
            phase) as_phase=$_ra_v ;;
            probe_pid) as_pid=$_ra_v ;;
            probe_start) as_start=$_ra_v ;;
        esac
    done < "$_ra_file"
    test "$as_version" = 1 || return 1
    case $as_stage in
        .okilum-update-*) ;;
        *) return 1 ;;
    esac
    case $as_stage in
        */*|..|.) return 1 ;;
    esac
    is_hex64 "$as_new_sha" && is_hex64 "$as_old_sha" || return 1
    case $as_phase in
        applying|probing|timed_out) ;;
        *) return 1 ;;
    esac
    is_uint "$as_pid" && is_uint "$as_start" || return 1
    return 0
}
# Returns 0 if /proc/net/unix lists a listening Unix stream socket for $1 (or
# $2 when non-empty), or on any doubt (/proc/net/unix unreadable, awk missing,
# unexpected header). Returns 1 only when /proc/net/unix is readable with the
# expected header and has no listening stream socket for those paths (#4564).
unix_socket_listening_sh() {
    test -r /proc/net/unix || return 0
    command -v awk >/dev/null 2>&1 || return 0
    _usl_rc=0
    awk -v p1="$1" -v p2="${2:-}" '
        BEGIN { rc = 1; seen = 0 }
        NR == 1 {
            if ($1 != "Num" || $4 != "Flags" || $5 != "Type" || $6 != "St") {
                rc = 2
                exit
            }
            seen = 1
            next
        }
        $4 == "00010000" && $5 == "0001" && $6 == "01" {
            line = $0
            for (i = 1; i <= 7; i++) {
                sub(/^[[:space:]]*[^[:space:]]+[[:space:]]+/, "", line)
            }
            if (line == p1 || (p2 != "" && line == p2)) {
                rc = 0
                exit
            }
        }
        END {
            if (!seen && rc != 2) rc = 2
            exit rc
        }
    ' /proc/net/unix 2>/dev/null || _usl_rc=$?
    case $_usl_rc in
        0) return 0 ;;
        1) return 1 ;;
        *) return 0 ;;
    esac
}
# Whether the display backend GPUI will select still accepts a socket
# connection (#4303). GPUI picks Wayland whenever WAYLAND_DISPLAY is non-empty
# and X11 only when WAYLAND_DISPLAY is unset/empty (`gpui::guess_compositor`),
# so only that chosen backend is checked. Returns 0 on any doubt (no display
# variable set, remote TCP DISPLAY, busy/slow compositor, or python3 error).
display_reachable_sh() {
    test -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" || return 0
    _dr_wl=
    _dr_xnum=
    if test -n "${WAYLAND_DISPLAY:-}"; then
        case $WAYLAND_DISPLAY in
            /*) _dr_wl=$WAYLAND_DISPLAY ;;
            *) _dr_wl=${XDG_RUNTIME_DIR:+${XDG_RUNTIME_DIR%/}/$WAYLAND_DISPLAY} ;;
        esac
        test -n "$_dr_wl" || return 0
    elif test -n "${DISPLAY:-}"; then
        _dr_d=$DISPLAY
        case $_dr_d in
            unix/*) _dr_d=${_dr_d#unix/} ;;
        esac
        case $_dr_d in
            :*)
                _dr_n=${_dr_d#:}
                _dr_n=${_dr_n%%.*}
                if is_uint "$_dr_n"; then
                    _dr_xnum=$_dr_n
                else
                    return 0
                fi
                ;;
            *)
                # Remote TCP DISPLAY: never treat as a local logout.
                return 0
                ;;
        esac
    fi
    if test "${display_probe_no_python:-0}" != 1 &&
        command -v timeout >/dev/null 2>&1 &&
        command -v python3 >/dev/null 2>&1; then
        _dr_rc=0
        env -u LD_LIBRARY_PATH -u LD_PRELOAD -u PYTHONHOME -u PYTHONPATH \
            timeout 2 python3 -I - "$_dr_wl" "$_dr_xnum" <<'PY' >/dev/null 2>&1 || _dr_rc=$?
import errno, socket, sys

wl = sys.argv[1]
xnum = sys.argv[2]
targets = []
if wl:
    targets.append(wl)
elif xnum:
    targets.append(f"/tmp/.X11-unix/X{xnum}")
    targets.append(f"\0/tmp/.X11-unix/X{xnum}")

busy_or_ok = {
    errno.EAGAIN,
    getattr(errno, "EWOULDBLOCK", errno.EAGAIN),
    errno.EINTR,
    errno.ETIMEDOUT,
    errno.EACCES,
    errno.EPERM,
}
refused = {
    errno.ENOENT,
    errno.ECONNREFUSED,
    errno.ENOTSOCK,
    errno.ECONNRESET,
}

saw_refused = False
for addr in targets:
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(1.0)
    try:
        s.connect(addr)
        sys.exit(0)
    except OSError as exc:
        if exc.errno in busy_or_ok:
            sys.exit(0)
        if exc.errno in refused:
            saw_refused = True
        else:
            sys.exit(0)
    finally:
        s.close()
sys.exit(42 if saw_refused else 0)
PY
        case $_dr_rc in
            0) return 0 ;;
            42) return 1 ;;
            124|137) display_probe_no_python=1 ;;
            # Any other exit (127 pyenv shim, 1 crash, etc.) is unknown: fall
            # through to the POSIX socket file check below.
        esac
    fi
    if test -n "$_dr_wl"; then
        test -S "$_dr_wl" || return 1
        _dr_wl_real=$(readlink -f "$_dr_wl" 2>/dev/null || :)
        unix_socket_listening_sh "$_dr_wl" "$_dr_wl_real"
        return
    fi
    if test -n "$_dr_xnum"; then
        if test -S "/tmp/.X11-unix/X$_dr_xnum"; then
            _dr_xreal=$(readlink -f "/tmp/.X11-unix/X$_dr_xnum" 2>/dev/null || :)
            unix_socket_listening_sh "/tmp/.X11-unix/X$_dr_xnum" "$_dr_xreal" && return 0
            unix_socket_listening_sh "@/tmp/.X11-unix/X$_dr_xnum" && return 0
            return 1
        fi
        if test -r /proc/net/unix && command -v awk >/dev/null 2>&1; then
            unix_socket_listening_sh "@/tmp/.X11-unix/X$_dr_xnum" && return 0
            return 1
        fi
        grep -qF "@/tmp/.X11-unix/X$_dr_xnum" /proc/net/unix 2>/dev/null && return 0
        return 1
    fi
    return 0
}
recovery_notice_sh() {
    test -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" && display_reachable_sh || return 0
    if command -v notify-send >/dev/null 2>&1 &&
        notify-send "Okilum update recovery" "$1"; then
        return 0
    fi
    if command -v zenity >/dev/null 2>&1; then
        zenity --warning --title="Okilum update recovery" --text="$1"
    elif command -v kdialog >/dev/null 2>&1; then
        kdialog --title "Okilum update recovery" --sorry "$1"
    fi
}
file_identity_sh() {
    _fi_raw=$(stat -c '%s %Y %y %i' "$1" 2>/dev/null) || return 1
    set -- $_fi_raw
    test "$#" -eq 6 || return 1
    _fi_ns=${4#*.}
    while test "${#_fi_ns}" -gt 1; do
        case $_fi_ns in
            0*) _fi_ns=${_fi_ns#0} ;;
            *) break ;;
        esac
    done
    printf '%s %s %s %s\n' "$1" "$2" "$_fi_ns" "$6"
}
verify_expected_json_sh() {
    command -v python3 >/dev/null 2>&1 || return 1
    python3 - "$1" "$2" "${3:-}" <<'PY'
import json, sys
def no_dups(pairs):
    d = {}
    for k, v in pairs:
        if k in d:
            raise ValueError("duplicate key")
        d[k] = v
    return d
def no_const(_):
    raise ValueError("non-json constant")
try:
    with open(sys.argv[1], "rb") as f:
        data = json.load(f, object_pairs_hook=no_dups, parse_constant=no_const)
except Exception:
    sys.exit(1)
if not isinstance(data, dict):
    sys.exit(1)
for k in ("platform", "channel", "version", "source", "filename", "sha256", "key", "fingerprint", "provenance_sha256"):
    if not isinstance(data.get(k), str):
        sys.exit(1)
for k in ("schema", "build", "size"):
    v = data.get(k)
    if isinstance(v, bool) or not isinstance(v, int) or v < 0 or v > (1 << 64) - 1:
        sys.exit(1)
if data["sha256"] != sys.argv[2]:
    sys.exit(1)
if sys.argv[3] and str(data["build"]) != sys.argv[3]:
    sys.exit(3)
PY
}
clear_incoming_build_record_sh() {
    test "${1##*/}" = Okilum.AppImage || return 0
    _ci_parent=${1%/*}
    if is_owned_regular_0600 "$_ci_parent/.appimage-build-incoming"; then
        rm -f -- "$_ci_parent/.appimage-build-incoming" && sync -- "$_ci_parent" || :
    fi
}
write_build_record_value_sh() {
    _wv_val=$1; _wv_dst=$2
    _wv_parent=${_wv_dst%/*}
    _wv_tmp=$(umask 077; mktemp "$_wv_parent/.appimage-build.tmp.XXXXXX") || return 1
    if printf '%s' "$_wv_val" > "$_wv_tmp" &&
        sync -- "$_wv_tmp" &&
        mv -fT -- "$_wv_tmp" "$_wv_dst" &&
        sync -- "$_wv_parent"; then
        return 0
    fi
    rm -f -- "$_wv_tmp" 2>/dev/null || :
    return 1
}
write_build_record_copy_sh() {
    _wb_src=$1; _wb_dst=$2
    _wb_parent=${_wb_dst%/*}
    is_owned_regular_0600 "$_wb_src" || return 1
    _wb_tmp=$(umask 077; mktemp "$_wb_parent/.appimage-build.tmp.XXXXXX") || return 1
    if cat -- "$_wb_src" > "$_wb_tmp" &&
        sync -- "$_wb_tmp" &&
        mv -fT -- "$_wb_tmp" "$_wb_dst" &&
        sync -- "$_wb_parent"; then
        return 0
    fi
    rm -f -- "$_wb_tmp" 2>/dev/null || :
    return 1
}
commit_incoming_build_record_sh() {
    test "${1##*/}" = Okilum.AppImage || return 0
    _cb_parent=${1%/*}
    is_owned_regular_0600 "$_cb_parent/.appimage-build-incoming" || return 0
    _cb_cur=$(file_identity_sh "$1") || return 0
    _cb_line=$(cat -- "$_cb_parent/.appimage-build-incoming" 2>/dev/null) || return 0
    if (
        set -- $_cb_line
        test "$#" -eq 5 && test "$2 $3 $4 $5" = "$_cb_cur"
    ); then
        mv -fT -- "$_cb_parent/.appimage-build-incoming" "$_cb_parent/.appimage-build" &&
            sync -- "$_cb_parent" ||
            printf '%s\n' 'Could not commit the incoming AppImage build record' >&2
    else
        rm -f -- "$_cb_parent/.appimage-build-incoming" && sync -- "$_cb_parent" || :
    fi
}
restore_previous_build_record_sh() {
    test "${2##*/}" = Okilum.AppImage || return 0
    _br_parent=${2%/*}
    clear_incoming_build_record_sh "$2"
    is_owned_regular_0600 "$1/previous-build-record" || return 0
    # The verified backup is the original inode, so its saved identity is
    # valid again as soon as the backup has been renamed to the target.
    write_build_record_copy_sh "$1/previous-build-record" "$_br_parent/.appimage-build" ||
        printf '%s\n' 'Could not restore the previous AppImage build record' >&2
}
offer_live_recovery_sh() {
    _ol_target=$1; _ol_stage=$2; _ol_pid=$3
    case $_ol_target in
        */*) _ol_parent=${_ol_target%/*}; [ -n "$_ol_parent" ] || _ol_parent=/ ;;
        *) _ol_parent=. ;;
    esac
    _ol_cli=$_ol_target
    _ol_launcher="$_ol_parent/okilum-launch"
    if test ! -L "$_ol_launcher" && test -f "$_ol_launcher" && test -x "$_ol_launcher"; then
        _ol_cli=$_ol_launcher
    fi
    _ol_msg="Okilum update (PID $_ol_pid) has not opened a window yet.
Previous version backup: $_ol_stage/previous.AppImage
CLI recovery: $_ol_cli --restore-previous-update"
    if test -t 0 && test -t 2; then
        printf '%s\nStop it and restore the previous version now? [y/N] ' "$_ol_msg" >&2
        _ol_reply=""
        IFS= read -r _ol_reply || _ol_reply=""
        case $_ol_reply in
            y|Y|yes|YES) return 0 ;;
            *) return 1 ;;
        esac
    fi
    if test -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" && display_reachable_sh; then
        if command -v zenity >/dev/null 2>&1; then
            if zenity --question --title="Okilum update did not open" \
                --ok-label="Restore previous version" \
                --cancel-label="Keep waiting" \
                --text="$_ol_msg" >/dev/null 2>&1; then
                return 0
            fi
            return 1
        fi
        if command -v kdialog >/dev/null 2>&1; then
            if kdialog --title "Okilum update did not open" \
                --yes-label "Restore previous version" \
                --no-label "Keep waiting" \
                --yesno "$_ol_msg" >/dev/null 2>&1; then
                return 0
            fi
            return 1
        fi
        if test -n "${DISPLAY:-}" && command -v xmessage >/dev/null 2>&1; then
            _ol_rc=0
            xmessage -center -title "Okilum update did not open" \
                -buttons "Restore previous version:101,Keep waiting:102" \
                -default "Keep waiting" "$_ol_msg" >/dev/null 2>&1 || _ol_rc=$?
            test "$_ol_rc" = 101 && return 0
            return 1
        fi
        if command -v notify-send >/dev/null 2>&1; then
            notify-send -u critical "Okilum update did not open" "$_ol_msg" >/dev/null 2>&1 || :
        fi
    fi
    printf '%s\n' "$_ol_msg" >&2
    return 1
}
"#
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApplyPhase {
    Applying,
    Probing,
    TimedOut,
}

impl ApplyPhase {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "applying" => Ok(Self::Applying),
            "probing" => Ok(Self::Probing),
            "timed_out" => Ok(Self::TimedOut),
            other => bail!("Invalid apply phase: {other}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApplyState {
    pub(crate) stage: String,
    pub(crate) new_sha256: String,
    pub(crate) old_sha256: String,
    pub(crate) phase: ApplyPhase,
    pub(crate) probe_pid: u32,
    pub(crate) probe_start: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryOutcome {
    Ready,
    RestoredPrevious {
        stage: PathBuf,
    },
    ProbeStillRunning {
        stage: PathBuf,
        previous: PathBuf,
        pid: u32,
        timed_out: bool,
    },
    HelperActive,
    HelperStarting,
    Unverified,
}

pub enum EnterManaged {
    Continue(Option<String>),
    Exit { code: i32, message: String },
}

pub fn launcher_path(image: &Path) -> PathBuf {
    image.with_file_name("okilum-launch")
}

pub(crate) fn apply_state_path(target: &Path) -> Result<PathBuf> {
    let parent = target.parent().context("Missing AppImage parent")?;
    let name = target.file_name().context("Missing AppImage name")?;
    let mut state_name = OsString::from(".");
    state_name.push(name);
    state_name.push(".apply-state");
    Ok(parent.join(state_name))
}

pub(crate) fn validate_apply_state_target(target: &Path) -> Result<()> {
    let state = apply_state_path(target)?;
    match fs::symlink_metadata(&state) {
        Ok(_) => {
            validate_owned_apply_state(&state)?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn validate_owned_apply_state(state: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(state)?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600,
        "Refusing unsafe AppImage apply state: {}",
        state.display()
    );
    Ok(metadata)
}

pub fn validate_owned_launcher(launcher: &Path) -> Result<()> {
    let fd = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(launcher)?;
    let metadata = fd.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
        "Refusing unowned AppImage launcher: {}",
        launcher.display()
    );
    let mut bytes = vec![0u8; LAUNCHER_HEADER.len()];
    use std::io::Read;
    let mut reader = fd;
    reader.read_exact(&mut bytes)?;
    ensure!(
        bytes.as_slice() == LAUNCHER_HEADER.as_bytes()
            || bytes.as_slice() == LEGACY_LAUNCHER_HEADER.as_bytes(),
        "Refusing foreign AppImage launcher: {}",
        launcher.display()
    );
    Ok(())
}

fn shell_single_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

pub(crate) fn launcher_body() -> String {
    let helpers = posix_recovery_helpers!();
    let unpacked = crate::unpacked::shell_helpers();
    format!(
        r#"set -e
case $target in
    */*) parent=${{target%/*}}; [ -n "$parent" ] || parent=/; target_name=${{target##*/}} ;;
    *) parent=.; target_name=$target ;;
esac
state="$parent/.$target_name.apply-state"
lock="$parent/.$target_name.update-lock"
{helpers}
{unpacked}
restore=0
for arg do
    case $arg in
        --) break ;;
        {RESTORE_FLAG}) restore=1; break ;;
    esac
done
if [ "$restore" = 0 ] && [ ! -e "$state" ] && [ ! -L "$state" ]; then
    runtime_exec "$@"
fi
if [ "$restore" = 1 ]; then
    _kept=0
    _dd=0
    for arg do
        if [ "$_kept" = 0 ]; then
            set --
            _kept=1
        fi
        if [ "$_dd" = 0 ] && [ "$arg" = "--" ]; then
            _dd=1
        elif [ "$_dd" = 0 ] && [ "$arg" = "{RESTORE_FLAG}" ]; then
            continue
        fi
        set -- "$@" "$arg"
    done
fi
if test -L "$target" || test ! -f "$target"; then
    printf '%s\n' "AppImage target is missing or unsafe: $target" >&2
    exit 1
fi
ilock_open=0
ulock_open=0
release_locks() {{
    if test "$ulock_open" = 1; then
        exec 9>&-
        ulock_open=0
    fi
    if test "$ilock_open" = 1; then
        exec 8>&-
        ilock_open=0
    fi
}}
acquire_install_lock() {{
    if test "$target_name" = Okilum.AppImage && is_owned_regular_file "$parent/.appimage-owner"; then
        ilock="$parent/.install-lock"
        if test -L "$ilock" || test -d "$ilock"; then
            printf '%s\n' "Refusing unsafe AppImage install lock: $ilock" >&2
            exit 1
        fi
        if test ! -e "$ilock"; then
            (umask 077; set -C; : > "$ilock") 2>/dev/null || :
        fi
        if ! is_owned_regular_file "$ilock"; then
            printf '%s\n' "Refusing unsafe AppImage install lock: $ilock" >&2
            exit 1
        fi
        exec 8<"$ilock"
        ilock_open=1
        if ! flock -x -w 15 8; then
            release_locks
            printf '%s\n' "Another AppImage installation is active" >&2
            exit 1
        fi
    fi
}}
open_lock() {{
    if test -L "$1" || test -d "$1"; then
        return 1
    fi
    if test ! -e "$1"; then
        (umask 077; set -C; : > "$1") 2>/dev/null || :
    fi
    is_owned_regular_0600 "$1"
}}
# Choose under the update lock, then start exactly that without it.
start_selected() {{
    select_build_sh
    release_locks
    exec_build_sh "$@"
}}
# $stage/started is durable, so an unfinished commit is repeated by the next start.
commit_confirmed() {{
    _cc_stage=$1
    commit_active_sh "$_cc_stage"
    if test -f "$_cc_stage/completed" || {{
        (umask 077; printf 'committed\n' > "$_cc_stage/completed.tmp") &&
        sync -- "$_cc_stage/completed.tmp" &&
        mv -- "$_cc_stage/completed.tmp" "$_cc_stage/completed"; }}; then
        commit_incoming_build_record_sh "$target"
        rm -f -- "$state" && sync -- "$_cc_stage" "$parent" || :
    fi
}}
launch_unverified() {{
    _uv_message="Okilum could not verify the interrupted update ($1). The installed AppImage and any backup were left in place. Starting the installed version."
    shift
    printf '%s\n' "$_uv_message" >&2
    recovery_notice_sh "$_uv_message" </dev/null >/dev/null 2>&1 8>&- 9>&- &
    if rm -f -- "$state"; then
        sync -- "$parent" || :
    fi
    start_selected "$@"
}}
verify_restore_files() {{
    verification_error="missing or unsafe AppImage file"
    is_owned_regular_file "$target" && is_owned_regular_file "$stage/previous.AppImage" || return 1
    verification_error="installed AppImage changed outside the updater"
    _cur_sha=$(sha256sum < "$target") && test "${{_cur_sha%% *}}" = "$as_new_sha" || return 1
    verification_error="previous AppImage checksum mismatch"
    _prev_sha=$(sha256sum < "$stage/previous.AppImage") && test "${{_prev_sha%% *}}" = "$as_old_sha"
}}
if test "$restore" = 1; then
    acquire_install_lock
fi
if test "$restore" = 1 || test -e "$state" || test -L "$state"; then
    if ! open_lock "$lock"; then
        release_locks
        printf '%s\n' "Refusing unsafe AppImage update lock: $lock" >&2
        exit 1
    fi
    exec 9<"$lock"
    ulock_open=1
    if test "$restore" = 1; then
        if ! flock -x -w 15 9; then
            release_locks
            printf '%s\n' "Another AppImage update operation is active" >&2
            exit 1
        fi
    elif ! flock -x -n 9; then
        # A healthy helper owns the transaction. Launch only if it is already
        # confirmed or the original image is still at the target.
        if ! test -e "$state" && ! test -L "$state"; then
            release_locks
            runtime_exec "$@"
        fi
        if read_apply_state_sh "$state"; then
            stage="$parent/$as_stage"
            if is_bound_stage "$stage" "$target_name" &&
                {{ test -f "$stage/started" || test -f "$stage/completed" ||
                   {{ test ! -L "$stage/previous.AppImage" && test "$target" -ef "$stage/previous.AppImage"; }}; }}; then
                release_locks
                runtime_exec "$@"
            fi
        fi
        message="The AppImage update is still starting"
        printf '%s\n' "$message" >&2
        recovery_notice_sh "$message" </dev/null >/dev/null 2>&1 9>&- &
        release_locks
        exit 1
    fi
    if test -e "$state" || test -L "$state"; then
        if ! read_apply_state_sh "$state"; then
            release_locks
            printf '%s\n' "Refusing unsafe AppImage apply state: $state" >&2
            exit 1
        fi
        stage="$parent/$as_stage"
        if ! is_bound_stage "$stage" "$target_name"; then
            launch_unverified "missing or unsafe update stage" "$@"
        fi
        if test -f "$stage/started" || test -f "$stage/completed"; then
            commit_confirmed "$stage"
            start_selected "$@"
        fi
        if test ! -L "$stage/previous.AppImage" && test -f "$stage/previous.AppImage" && test "$target" -ef "$stage/previous.AppImage"; then
            if rm -f -- "$stage/previous.AppImage" && sync -- "$stage"; then
                clear_incoming_build_record_sh "$target"
                rm -f -- "$state" && sync -- "$parent" || :
            fi
            start_selected "$@"
        fi
        if ! is_owned_regular_file "$target"; then
            launch_unverified "unsafe installed file" "$@"
        fi
        if test ! -e "$stage/previous.AppImage" && test ! -L "$stage/previous.AppImage" &&
            _cur_sha=$(sha256sum < "$target") && test "${{_cur_sha%% *}}" = "$as_old_sha"; then
            finish_restore_sh "$stage"
            start_selected "$@"
        fi
        if ! verify_restore_files; then
            launch_unverified "$verification_error" "$@"
        fi
        if test "$as_pid" != 0 && child_alive "$as_pid" "$as_start"; then
            if test "$restore" = 0 && ! offer_live_recovery_sh "$target" "$stage" "$as_pid"; then
                release_locks
                exit 1
            fi
            if ! test -f "$stage/started"; then
                stop_probe_tree "$as_pid" "$as_start"
            fi
            if test -f "$stage/started"; then
                commit_confirmed "$stage"
                start_selected "$@"
            fi
            if child_alive "$as_pid" "$as_start"; then
                release_locks
                printf '%s\n' "Could not stop the pending AppImage update" >&2
                exit 1
            fi
            # A user may have changed either file while the dialog was open.
            if ! verify_restore_files; then
                launch_unverified "$verification_error" "$@"
            fi
        fi
        mv -f -- "$stage/previous.AppImage" "$target"
        finish_restore_sh "$stage"
        if test ! -L "$stage/apply.log" && test -w "$stage"; then
            printf '%s\n' 'Recovered interrupted AppImage update; restored previous AppImage' >> "$stage/apply.log" 2>/dev/null || :
        fi
        if is_owned_regular_0600 "$stage/apply-interrupted"; then
            start_selected "$@"
        fi
        {ROLLED_BACK_ENV}="$stage" start_selected "$@"
    fi
    if test "$restore" = 0; then
        start_selected "$@"
    fi
fi
best_stage=""
for candidate in "$parent"/.okilum-update-*; do
    is_bound_stage "$candidate" "$target_name" || continue
    is_owned_regular_file "$candidate/completed" || continue
    is_owned_regular_file "$candidate/previous.AppImage" || continue
    test -x "$candidate/previous.AppImage" || continue
    if test -z "$best_stage" || test "$candidate/completed" -nt "$best_stage/completed"; then
        best_stage=$candidate
    fi
done
if test -z "$best_stage"; then
    release_locks
    printf '%s\n' "No previous AppImage update found to restore." >&2
    exit 1
fi
if ! is_owned_regular_file "$target"; then
    release_locks
    printf '%s\n' "AppImage target is missing or unsafe: $target" >&2
    exit 1
fi
if ! is_owned_regular_0600 "$best_stage/expected-sha256" || ! is_owned_regular_0600 "$best_stage/previous-sha256"; then
    release_locks
    printf '%s\n' "Cannot verify completed update backup: missing or unsafe checksum receipt" >&2
    exit 1
fi
_exp_sha=$(cat -- "$best_stage/expected-sha256")
_cur_sha=$(sha256sum < "$target")
if ! is_hex64 "$_exp_sha" || test "${{_cur_sha%% *}}" != "$_exp_sha"; then
    release_locks
    printf '%s\n' "Installed AppImage changed outside the updater; leaving it and the backup in place" >&2
    exit 1
fi
refuse_restore() {{
    release_locks
    printf '%s\n' "$1" >&2
    exit 1
}}
# Everything that names a build has to agree before anything is written: a wrong
# number bound to a file would decide every later start (#4238).
read_stage_build_sh "$best_stage"
_known_build=$stage_build
_cur_id=$(file_identity_sh "$target") || refuse_restore "Could not read the installed AppImage"
for _record in "$parent/.appimage-build-incoming" "$parent/.appimage-build"; do
    test "$target_name" = Okilum.AppImage && record_build_sh "$_record" "$_cur_id" || continue
    test -n "$_known_build" || _known_build=$build
    test "$build" = "$_known_build" ||
        refuse_restore "Build receipts of the installed AppImage disagree; nothing was changed"
done
if test -e "$best_stage/expected.json" || test -L "$best_stage/expected.json"; then
    _json_rc=0
    is_owned_regular_file "$best_stage/expected.json" &&
        verify_expected_json_sh "$best_stage/expected.json" "$_exp_sha" "$_known_build" || _json_rc=$?
    case $_json_rc in
        0) ;;
        3) refuse_restore "Build receipts of the installed AppImage disagree; nothing was changed" ;;
        *) refuse_restore "Completed update metadata receipt is unsafe or conflicts with checksum receipt" ;;
    esac
fi
_prev_exp=$(cat -- "$best_stage/previous-sha256")
_prev_sha=$(sha256sum < "$best_stage/previous.AppImage")
if ! is_hex64 "$_prev_exp" || test "${{_prev_sha%% *}}" != "$_prev_exp"; then
    release_locks
    printf '%s\n' "Previous AppImage checksum mismatch" >&2
    exit 1
fi
# The rename below is the whole restore. Before it both files get a bound build
# record, the installed one too: a copy from a backup has lost its own (#4238).
# Then no start reads the selection, and it changes only after the rename.
_cur_bound=""
_prev_build=""
if test "$target_name" = Okilum.AppImage && is_owned_regular_file "$parent/.appimage-owner"; then
    _pbr=$(receipt_build_sh "$best_stage" previous-build-record) || _pbr=""
    _prev_build=$(receipt_build_sh "$best_stage" previous-build) || _prev_build=""
    test -n "$_prev_build" || _prev_build=$_pbr
    test -z "$_pbr" || test "$_pbr" = "$_prev_build" ||
        refuse_restore "Build receipts of the previous AppImage disagree; nothing was changed"
    if test -n "$stage_build"; then
        test "$(cat -- "$parent/.appimage-build" 2>/dev/null)" = "$stage_build $_cur_id" ||
            write_build_record_value_sh "$stage_build $_cur_id" "$parent/.appimage-build" ||
            refuse_restore "Could not record the installed build before restore"
        _cur_bound=1
    else
        commit_incoming_build_record_sh "$target"
        if bound_build_sh; then _cur_bound=1; fi
    fi
    if test -z "$_prev_build"; then
        _prev_build=$(receipt_build_sh "$best_stage" previous-unpacked-build) || _prev_build=""
    fi
    if test -n "$_prev_build"; then
        if ! _prev_id=$(file_identity_sh "$best_stage/previous.AppImage") ||
            ! write_build_record_value_sh "$_prev_build $_prev_id" "$parent/.appimage-build-incoming"; then
            refuse_restore "Could not stage previous AppImage build record before restore"
        fi
    fi
fi
# Without both records the selection could decide for the wrong file. Without
# a selection the AppImage itself runs, which is right on either side.
if test "$target_name" = Okilum.AppImage &&
    {{ test -z "$_cur_bound" || test -z "$_prev_build"; }}; then
    drop_active_sh ||
        refuse_restore "Could not deselect the installed build before restore"
fi
mv -f -- "$best_stage/previous.AppImage" "$target"
sync -- "$target" "$parent" || :
if test -n "$_prev_build"; then
    commit_incoming_build_record_sh "$target"
elif test "$target_name" = Okilum.AppImage; then
    clear_incoming_build_record_sh "$target"
    if is_owned_regular_file "$parent/.appimage-build"; then
        rm -f -- "$parent/.appimage-build" && sync -- "$parent" || :
    fi
fi
# The restored build may be older and bring a launcher that reads only this.
restore_active_sh "$best_stage" || drop_active_sh || :
if test ! -L "$best_stage/apply.log" && test -w "$best_stage"; then
    printf '%s\n' 'Explicitly restored previous AppImage' >> "$best_stage/apply.log" 2>/dev/null || :
fi
{ROLLED_BACK_ENV}="$best_stage" start_selected "$@"
"#
    )
}

pub(crate) fn launcher_script(image: &Path) -> Result<String> {
    let target = image.to_str().context("AppImage path is not UTF-8")?;
    ensure!(
        !target.chars().any(|c| c == '\0'),
        "AppImage path contains NUL"
    );
    let quoted_target = shell_single_quote(target);
    let body = launcher_body();
    Ok(format!(
        "{LAUNCHER_HEADER}set -eu\ntarget={quoted_target}\n{body}"
    ))
}

pub(crate) fn write_launcher(launcher: &Path, image: &Path) -> Result<()> {
    let contents = launcher_script(image)?;
    if launcher.symlink_metadata().is_ok() {
        validate_owned_launcher(launcher)?;
        if fs::read(launcher).ok().as_deref() == Some(contents.as_bytes()) {
            return Ok(());
        }
    }
    let parent = launcher.parent().context("Missing launcher parent")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(contents.as_bytes())?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    temp.as_file().sync_all()?;
    if launcher.symlink_metadata().is_ok() {
        validate_owned_launcher(launcher)?;
        temp.persist(launcher)?;
    } else {
        match temp.persist_noclobber(launcher) {
            Ok(_) => {}
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                validate_owned_launcher(launcher)?;
                let mut retry = tempfile::NamedTempFile::new_in(parent)?;
                retry.write_all(contents.as_bytes())?;
                retry
                    .as_file()
                    .set_permissions(fs::Permissions::from_mode(0o755))?;
                retry.as_file().sync_all()?;
                retry.persist(launcher)?;
            }
            Err(error) => return Err(error.error.into()),
        }
    }
    File::open(parent)?.sync_all()?;
    Ok(())
}

pub(crate) fn read_apply_state(state: &Path) -> Result<Option<ApplyState>> {
    match fs::symlink_metadata(state) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    validate_owned_apply_state(state)?;
    let fd = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(state)?;
    let metadata = fd.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600,
        "Refusing unsafe AppImage apply state: {}",
        state.display()
    );
    let mut text = String::new();
    use std::io::Read;
    let mut reader = fd;
    reader.read_to_string(&mut text)?;
    let parsed = parse_apply_state(&text)?;
    Ok(Some(parsed))
}

fn parse_apply_state(text: &str) -> Result<ApplyState> {
    let mut version = None;
    let mut stage = None;
    let mut new_sha256 = None;
    let mut old_sha256 = None;
    let mut phase = None;
    let mut probe_pid = None;
    let mut probe_start = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "version" => version = value.parse::<u64>().ok(),
            "stage" => stage = Some(value.to_owned()),
            "new_sha256" => new_sha256 = Some(value.to_owned()),
            "old_sha256" => old_sha256 = Some(value.to_owned()),
            "phase" => phase = Some(ApplyPhase::parse(value)?),
            "probe_pid" => probe_pid = value.parse::<u32>().ok(),
            "probe_start" => probe_start = value.parse::<u64>().ok(),
            _ => {}
        }
    }
    ensure!(version == Some(1), "Unsupported apply state version");
    let stage = stage.context("Missing apply state stage")?;
    ensure!(
        stage.starts_with(".okilum-update-")
            && !stage.contains('/')
            && stage != "."
            && stage != "..",
        "Unsafe apply state stage name"
    );
    let new_sha256 = new_sha256.context("Missing apply state new_sha256")?;
    let old_sha256 = old_sha256.context("Missing apply state old_sha256")?;
    ensure!(
        crate::hex(&new_sha256, 64) && crate::hex(&old_sha256, 64),
        "Invalid apply state checksum"
    );
    Ok(ApplyState {
        stage,
        new_sha256,
        old_sha256,
        phase: phase.context("Missing apply state phase")?,
        probe_pid: probe_pid.context("Missing apply state probe_pid")?,
        probe_start: probe_start.context("Missing apply state probe_start")?,
    })
}

fn proc_stat_info_in(proc_root: &Path, pid: u32) -> Option<(char, u32, u64)> {
    let text = fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let rest = text.rsplit_once(')')?.1;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse::<u32>().ok()?;
    let starttime = fields.nth(17)?.parse::<u64>().ok()?;
    Some((state, ppid, starttime))
}

/// `<pid>:<start time>`: how APPLY recognises this process, and no other one that
/// gets the same PID later. Only the PID if /proc cannot tell.
pub(crate) fn process_identity(pid: u32) -> String {
    match proc_stat_info_in(Path::new("/proc"), pid) {
        Some((_, _, start)) => format!("{pid}:{start}"),
        None => pid.to_string(),
    }
}

pub(crate) fn process_alive_in(proc_root: &Path, pid: u32, expected_start: u64) -> bool {
    if pid == 0 {
        return false;
    }
    if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        return false;
    }
    let Some((state, _, starttime)) = proc_stat_info_in(proc_root, pid) else {
        return false;
    };
    if matches!(state, 'Z' | 'X') {
        return false;
    }
    expected_start == 0 || starttime == expected_start
}

fn process_alive(pid: u32, expected_start: u64) -> bool {
    process_alive_in(Path::new("/proc"), pid, expected_start)
}

fn descendants_of(proc_root: &Path, root_pid: u32) -> Vec<(u32, u64)> {
    let mut queue = vec![root_pid];
    let mut found = Vec::new();
    while !queue.is_empty() {
        let mut next = Vec::new();
        let Ok(entries) = fs::read_dir(proc_root) else {
            break;
        };
        let mut all = Vec::new();
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if let Some((state, ppid, starttime)) = proc_stat_info_in(proc_root, pid) {
                if !matches!(state, 'Z' | 'X') {
                    all.push((pid, ppid, starttime));
                }
            }
        }
        for parent in queue {
            for &(pid, ppid, starttime) in &all {
                if ppid == parent && pid != root_pid && !found.iter().any(|&(p, _)| p == pid) {
                    found.push((pid, starttime));
                    next.push(pid);
                }
            }
        }
        queue = next;
    }
    found.reverse();
    found
}

fn stop_probe_tree(pid: u32, expected_start: u64) {
    if pid == 0 || pid == std::process::id() || !process_alive(pid, expected_start) {
        return;
    }
    let desc = descendants_of(Path::new("/proc"), pid);
    for &(dpid, dstart) in &desc {
        if dpid != std::process::id() && process_alive(dpid, dstart) {
            unsafe { libc::kill(dpid as libc::pid_t, libc::SIGTERM) };
        }
    }
    if process_alive(pid, expected_start) {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
    let term_deadline = Instant::now() + Duration::from_secs(5);
    while process_alive(pid, expected_start) && Instant::now() < term_deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    for &(dpid, dstart) in &desc {
        if dpid != std::process::id() && process_alive(dpid, dstart) {
            unsafe { libc::kill(dpid as libc::pid_t, libc::SIGKILL) };
        }
    }
    if process_alive(pid, expected_start) {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
    let kill_deadline = Instant::now() + Duration::from_secs(2);
    while process_alive(pid, expected_start) && Instant::now() < kill_deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn validate_stage_dir(target: &Path, stage_name: &str) -> Result<PathBuf> {
    ensure!(
        stage_name.starts_with(".okilum-update-")
            && !stage_name.contains('/')
            && stage_name != "."
            && stage_name != "..",
        "Invalid update stage name"
    );
    let stage = target
        .parent()
        .context("Missing AppImage parent")?
        .join(stage_name);
    ensure!(
        crate::is_private_stage_dir(&stage)?
            && crate::classify_stage_binding(&stage, target) == crate::StageBinding::Owned,
        "Refusing unsafe or unbound update stage: {}",
        stage.display()
    );
    Ok(stage)
}

fn is_confirmed(stage: &Path) -> bool {
    fs::symlink_metadata(stage.join("started")).is_ok_and(|m| m.is_file())
        || fs::symlink_metadata(stage.join("completed")).is_ok_and(|m| m.is_file())
}

pub(crate) fn is_interrupted_stage(stage: &Path) -> bool {
    fs::symlink_metadata(stage.join("apply-interrupted")).is_ok_and(|m| {
        m.is_file()
            && m.nlink() == 1
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o777 == 0o600
    })
}

pub(crate) fn commit_and_clear_state(stage: &Path, target: &Path, parent: &Path) -> Result<()> {
    crate::unpacked::commit_active_from_stage(target, stage);
    if !fs::symlink_metadata(stage.join("completed")).is_ok_and(|m| m.is_file()) {
        crate::atomic_receipt(&stage.join("completed"), b"committed\n")?;
    }
    let _ = crate::installation::promote_incoming_build(target);
    remove_apply_state_for_stage(target, stage)?;
    File::open(stage)?.sync_all()?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// `started` is durable, so an unfinished commit is repeated by the next start.
fn finish_commit(stage: &Path, target: &Path, parent: &Path) {
    if let Err(error) = commit_and_clear_state(stage, target, parent) {
        eprintln!("The next start finishes the AppImage update records: {error:#}");
    }
}

pub(crate) fn remove_apply_state_for_stage(target: &Path, stage: &Path) -> Result<()> {
    let state_path = apply_state_path(target)?;
    let Some(parsed) = read_apply_state(&state_path)? else {
        return Ok(());
    };
    if stage
        .file_name()
        .is_some_and(|name| name == std::ffi::OsStr::new(&parsed.stage))
    {
        fs::remove_file(&state_path)?;
        if let Some(parent) = target.parent() {
            File::open(parent)?.sync_all()?;
        }
    }
    Ok(())
}

pub(crate) fn referenced_stage(target: &Path) -> Result<Option<PathBuf>> {
    read_apply_state(&apply_state_path(target)?)?
        .map(|state| validate_stage_dir(target, &state.stage))
        .transpose()
}

pub(crate) fn acquire_lock_wait(target: &Path, timeout: Duration) -> Result<Option<File>> {
    let deadline = Instant::now() + timeout;
    loop {
        match crate::update_lock(target) {
            Ok(lock) => return Ok(Some(lock)),
            Err(error)
                if error
                    .to_string()
                    .contains("Another AppImage updater is active") =>
            {
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error),
        }
    }
}

fn verify_restore(target: &Path, stage: &Path, state: &ApplyState) -> Result<()> {
    let target_meta = fs::symlink_metadata(target)?;
    ensure!(
        target_meta.is_file()
            && target_meta.nlink() == 1
            && target_meta.uid() == unsafe { libc::geteuid() },
        "Refusing recovery on linked, symlinked, or foreign AppImage: {}",
        target.display()
    );
    let previous = stage.join("previous.AppImage");
    let prev_meta = fs::symlink_metadata(&previous)?;
    ensure!(
        prev_meta.is_file()
            && prev_meta.nlink() == 1
            && prev_meta.uid() == unsafe { libc::geteuid() },
        "Refusing recovery from linked, symlinked, or foreign backup: {}",
        previous.display()
    );
    ensure!(
        crate::sha(target)? == state.new_sha256,
        "installed AppImage changed outside the updater"
    );
    ensure!(
        crate::sha(&previous)? == state.old_sha256,
        "previous AppImage checksum mismatch"
    );
    Ok(())
}

/// Where tests interrupt a restore, or make one of its steps fail.
#[cfg(not(test))]
pub(crate) fn checkpoint(_step: &str) -> std::io::Result<()> {
    Ok(())
}
#[cfg(test)]
pub(crate) use rollback_tests::checkpoint;

fn sync_restored(target: &Path, parent: &Path) -> std::io::Result<()> {
    checkpoint("sync")?;
    File::open(target)?.sync_all()?;
    File::open(parent)?.sync_all()
}

/// Tidy up once the previous image is back at `target`. Which build starts
/// does not depend on it, so nothing here is an error to the caller: a failure
/// keeps the apply state, and the next start repeats all of this (#4238).
/// The shell twin is `finish_restore_sh`.
fn finish_restore(target: &Path, parent: &Path, stage: &Path) {
    let tidied = (|| -> Result<()> {
        let synced = sync_restored(target, parent);
        checkpoint("record")?;
        if let Some(old_build) = restored_build(target, stage) {
            let _ = crate::installation::restore_build_record(target, old_build);
        } else {
            let _ = crate::installation::promote_incoming_build(target);
        }
        checkpoint("active")?;
        if receipts_disagree(stage) && crate::installation::recorded_build_for(target).is_none() {
            // The build is unknown, so no selection may name one.
            crate::unpacked::remove_active(target)?;
        } else {
            crate::unpacked::restore_unpacked_active_from_stage(target, stage)?;
        }
        synced?;
        checkpoint("state")?;
        remove_apply_state_for_stage(target, stage)
    })();
    if let Err(error) = tidied {
        eprintln!("The previous AppImage is back; the next start finishes the clean-up: {error:#}");
    }
}

fn restore_verified(target: &Path, parent: &Path, stage: &Path) -> Result<()> {
    // This rename is the whole rollback.
    fs::rename(stage.join("previous.AppImage"), target)?;
    finish_restore(target, parent, stage);
    let log = stage.join("apply.log");
    if !fs::symlink_metadata(&log).is_ok_and(|m| m.file_type().is_symlink()) {
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&log)
        {
            let _ = writeln!(
                file,
                "Recovered interrupted AppImage update; restored previous AppImage"
            );
        }
    }
    Ok(())
}

fn recover_pre_rename_link(target: &Path, parent: &Path, stage: &Path) -> Result<bool> {
    let previous = stage.join("previous.AppImage");
    let Ok(old) = fs::symlink_metadata(&previous) else {
        return Ok(false);
    };
    let current = fs::symlink_metadata(target)?;
    if old.is_file() && old.dev() == current.dev() && old.ino() == current.ino() {
        fs::remove_file(&previous)
            .with_context(|| format!("Remove abandoned update link {}", previous.display()))?;
        File::open(stage)?.sync_all()?;
        let _ = crate::installation::promote_incoming_build(target);
        remove_apply_state_for_stage(target, stage)?;
        File::open(parent)?.sync_all()?;
        return Ok(true);
    }
    Ok(false)
}

/// Clear only the validated recovery record. The user may still need the
/// backup, or may already have put a working image at the target.
fn discard_unverified(target: &Path, state_path: &Path, error: anyhow::Error) -> RecoveryOutcome {
    let message = format!(
        "Okilum could not verify the interrupted update for {} ({error:#}). The installed AppImage and any backup were left in place.",
        target.display()
    );
    eprintln!("{message}");
    if let Err(error) = fs::remove_file(state_path)
        .and_then(|_| File::open(state_path.parent().unwrap())?.sync_all())
    {
        eprintln!("Could not clear AppImage apply state: {error}");
    }
    recovery_notice(&message);
    RecoveryOutcome::Unverified
}

fn recovery_notice(message: &str) {
    if let Ok(mut child) = Command::new("/bin/sh")
        .args([
            "-c",
            concat!(posix_recovery_helpers!(), "\nrecovery_notice_sh \"$1\""),
            "okilum-recovery",
            message,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

pub(crate) fn recover_internal(
    target: &Path,
    kill_live_probe: bool,
    wait_for_lock: Duration,
) -> Result<RecoveryOutcome> {
    ensure!(target.is_absolute(), "APPIMAGE path must be absolute");
    let parent = target.parent().context("Missing AppImage parent")?;
    let state_path = apply_state_path(target)?;
    let initial_state = read_apply_state(&state_path)?;
    let target_meta = fs::symlink_metadata(target)?;
    let owned_target = target_meta.is_file() && target_meta.uid() == unsafe { libc::geteuid() };
    if initial_state.is_none() && (!owned_target || target_meta.nlink() == 1) {
        return Ok(RecoveryOutcome::Ready);
    }
    ensure!(owned_target, "AppImage must be a regular file owned by you");
    let Some(_lock) = acquire_lock_wait(target, wait_for_lock)? else {
        // Read again because a helper can publish state after our first read.
        if let Some(state) = read_apply_state(&state_path)? {
            if let Ok(stage) = validate_stage_dir(target, &state.stage) {
                let linked_original = fs::symlink_metadata(stage.join("previous.AppImage"))
                    .is_ok_and(|m| {
                        m.is_file() && target_meta.dev() == m.dev() && target_meta.ino() == m.ino()
                    });
                if is_confirmed(&stage) || linked_original {
                    return Ok(RecoveryOutcome::HelperActive);
                }
            }
            return Ok(RecoveryOutcome::HelperStarting);
        }
        return Ok(RecoveryOutcome::HelperActive);
    };
    let Some(state) = read_apply_state(&state_path)? else {
        if target_meta.nlink() > 1 {
            for stage in crate::owned_stages(target)? {
                let _ = recover_pre_rename_link(target, parent, &stage)?;
            }
        }
        return Ok(RecoveryOutcome::Ready);
    };
    let stage = match validate_stage_dir(target, &state.stage) {
        Ok(stage) => stage,
        Err(error) => return Ok(discard_unverified(target, &state_path, error)),
    };
    if is_confirmed(&stage) {
        finish_commit(&stage, target, parent);
        return Ok(RecoveryOutcome::Ready);
    }
    if recover_pre_rename_link(target, parent, &stage)? {
        return Ok(RecoveryOutcome::Ready);
    }
    if fs::symlink_metadata(stage.join("previous.AppImage"))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        && crate::sha(target).is_ok_and(|sha| sha == state.old_sha256)
    {
        finish_restore(target, parent, &stage);
        return Ok(RecoveryOutcome::Ready);
    }
    if let Err(error) = verify_restore(target, &stage, &state) {
        return Ok(discard_unverified(target, &state_path, error));
    }
    if kill_live_probe
        && state.probe_pid != 0
        && state.probe_pid != std::process::id()
        && initial_state.as_ref().is_some_and(|initial| {
            initial.stage == state.stage
                && initial.probe_pid == state.probe_pid
                && initial.probe_start == state.probe_start
        })
    {
        stop_probe_tree(state.probe_pid, state.probe_start);
        if let Err(error) = verify_restore(target, &stage, &state) {
            return Ok(discard_unverified(target, &state_path, error));
        }
    }
    if is_confirmed(&stage) {
        finish_commit(&stage, target, parent);
        return Ok(RecoveryOutcome::Ready);
    }
    if state.probe_pid != 0 && process_alive(state.probe_pid, state.probe_start) {
        return Ok(RecoveryOutcome::ProbeStillRunning {
            previous: stage.join("previous.AppImage"),
            stage,
            pid: state.probe_pid,
            timed_out: state.phase == ApplyPhase::TimedOut,
        });
    }
    restore_verified(target, parent, &stage)?;
    Ok(RecoveryOutcome::RestoredPrevious { stage })
}

pub fn recover_startup(target: &Path) -> Result<RecoveryOutcome> {
    recover_internal(target, false, Duration::ZERO)
}

pub(crate) fn recover_for_managed_handoff(target: &Path) -> Result<RecoveryOutcome> {
    recover_internal(target, false, Duration::ZERO)
}

pub(crate) fn recover_interrupted_at_path(target: &Path) -> Result<()> {
    match recover_internal(target, false, Duration::ZERO)? {
        RecoveryOutcome::Ready => Ok(()),
        RecoveryOutcome::Unverified => bail!("The interrupted AppImage update could not be verified"),
        RecoveryOutcome::HelperActive | RecoveryOutcome::HelperStarting => bail!("Another AppImage updater is active"),
        RecoveryOutcome::RestoredPrevious { .. } => bail!(
            "An interrupted AppImage update did not confirm and the previous version was restored. Quit and reopen Okilum to run the restored version."
        ),
        RecoveryOutcome::ProbeStillRunning { previous, pid, .. } => bail!(
            "An AppImage update is still starting (PID {pid}) and has not confirmed. Quit Okilum and run with {RESTORE_FLAG}, or restore {} while Okilum is closed.",
            previous.display()
        ),
    }
}

/// The build of the restored `target`. If the receipts of `stage` name
/// different builds, only a record bound to that very file counts.
fn restored_build(target: &Path, stage: &Path) -> Option<u64> {
    if receipts_disagree(stage) {
        return crate::installation::bound_build(&stage.join("previous-build-record"), target);
    }
    let [number, record] = previous_builds(stage, false);
    number.or(record)
}

/// Both receipts of the previous build are well-formed and name different builds.
pub(crate) fn receipts_disagree(stage: &Path) -> bool {
    matches!(previous_builds(stage, false), [Some(number), Some(record)] if number != record)
}

fn previous_builds(stage: &Path, private: bool) -> [Option<u64>; 2] {
    ["previous-build", "previous-build-record"].map(|name| receipt_build(stage, name, private))
}

/// The build that a receipt of `stage` names: one number, or in
/// `previous-build-record` a build and the four numbers of a file identity.
/// Anything else is malformed and counts as absent, and so does a file that is
/// not ours alone; `private` also asks for mode 0600. The shell twin is
/// `receipt_build_sh`.
pub(crate) fn receipt_build(stage: &Path, name: &str, private: bool) -> Option<u64> {
    let path = stage.join(name);
    let meta = fs::symlink_metadata(&path).ok()?;
    let own = meta.is_file() && meta.nlink() == 1 && meta.uid() == unsafe { libc::geteuid() };
    (own && (!private || meta.mode() & 0o7777 == 0o600)).then_some(())?;
    let text = fs::read_to_string(path).ok()?;
    let mut fields: Vec<&str> = text.split([' ', '\t', '\n']).collect();
    fields.retain(|field| !field.is_empty());
    if name != "previous-build-record" {
        fields.extend(["0"; 4]);
    }
    let [build, size, mtime, nsec, inode] = fields[..] else {
        return None;
    };
    let mtime = mtime.strip_prefix('-').unwrap_or(mtime);
    let numbers = [size, mtime, nsec, inode]
        .iter()
        .all(|field| !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit()));
    numbers.then(|| crate::installation::parse_build(build).filter(|build| *build > 0))?
}

fn read_sha256_file(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.is_file()
                    && meta.nlink() == 1
                    && meta.uid() == unsafe { libc::geteuid() }
                    && meta.mode() & 0o7777 == 0o600,
                "Refusing unsafe checksum file: {}",
                path.display()
            );
            let text = fs::read_to_string(path)?;
            let digest = text.trim().to_owned();
            ensure!(
                crate::hex(&digest, 64),
                "Invalid checksum in {}",
                path.display()
            );
            Ok(Some(digest))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn restore_completed_previous(target: &Path, wait_for_lock: Duration) -> Result<RecoveryOutcome> {
    ensure!(target.is_absolute(), "APPIMAGE path must be absolute");
    let parent = target.parent().context("Missing AppImage parent")?;
    let target_meta = fs::symlink_metadata(target)?;
    ensure!(
        target_meta.is_file()
            && target_meta.nlink() == 1
            && target_meta.uid() == unsafe { libc::geteuid() },
        "Refusing restore on linked, symlinked, or foreign AppImage: {}",
        target.display()
    );
    let _install_lock = crate::installation::lock_install_if_managed(target)?;
    let Some(_lock) = acquire_lock_wait(target, wait_for_lock)? else {
        return Ok(RecoveryOutcome::HelperActive);
    };
    if read_apply_state(&apply_state_path(target)?)?.is_some() {
        return Ok(RecoveryOutcome::HelperStarting);
    }
    let mut completed = Vec::new();
    for stage in crate::owned_stages(target)? {
        let Ok(done_meta) = fs::symlink_metadata(stage.join("completed")) else {
            continue;
        };
        if !done_meta.is_file()
            || done_meta.nlink() != 1
            || done_meta.uid() != unsafe { libc::geteuid() }
        {
            continue;
        }
        let previous = stage.join("previous.AppImage");
        let Ok(prev_meta) = fs::symlink_metadata(&previous) else {
            continue;
        };
        if prev_meta.is_file()
            && prev_meta.nlink() == 1
            && prev_meta.uid() == unsafe { libc::geteuid() }
            && prev_meta.permissions().mode() & 0o111 != 0
        {
            completed.push((done_meta.modified()?, stage));
        }
    }
    completed.sort();
    let Some((_, stage)) = completed.pop() else {
        return Ok(RecoveryOutcome::Ready);
    };
    let target_meta = fs::symlink_metadata(target)?;
    ensure!(
        target_meta.is_file()
            && target_meta.nlink() == 1
            && target_meta.uid() == unsafe { libc::geteuid() },
        "Refusing restore on linked, symlinked, or foreign AppImage: {}",
        target.display()
    );
    let previous = stage.join("previous.AppImage");
    let expected_sha = read_sha256_file(&stage.join("expected-sha256"))?
        .context("Cannot verify completed update backup: missing expected-sha256 receipt")?;
    let previous_sha = read_sha256_file(&stage.join("previous-sha256"))?
        .context("Cannot verify completed update backup: missing previous-sha256 receipt")?;
    let expected_json = stage.join("expected.json");
    let mut release_build = None;
    match fs::symlink_metadata(&expected_json) {
        Ok(meta) => {
            ensure!(
                meta.is_file() && meta.nlink() == 1 && meta.uid() == unsafe { libc::geteuid() },
                "Refusing unsafe completed update metadata: {}",
                expected_json.display()
            );
            let expected: crate::Release = serde_json::from_slice(&fs::read(&expected_json)?)?;
            ensure!(
                expected.sha256 == expected_sha,
                "completed update checksum receipt mismatch"
            );
            release_build = Some(expected.build);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    ensure!(
        crate::sha(target)? == expected_sha,
        "installed AppImage changed outside the updater"
    );
    ensure!(
        crate::sha(&previous)? == previous_sha,
        "previous AppImage checksum mismatch"
    );
    // Everything that names a build has to agree before anything is written: a
    // wrong number bound to a file would decide every later start (#4238).
    let stage_build = crate::unpacked::stage_build(&stage);
    let agree = |builds: &[Option<u64>]| {
        let mut known = builds.iter().flatten();
        known
            .next()
            .is_none_or(|first| known.all(|build| build == first))
    };
    ensure!(
        agree(&[
            stage_build,
            release_build,
            crate::installation::recorded_build_for(target),
            crate::installation::committed_build(target),
        ]),
        "Build receipts of the installed AppImage disagree; nothing was changed"
    );
    let [number, record] = previous_builds(&stage, true);
    ensure!(
        _install_lock.is_none() || agree(&[number, record]),
        "Build receipts of the previous AppImage disagree; nothing was changed"
    );
    // The rename below is the whole restore. Before it both files get a bound
    // build record, the installed one too: a copy from a backup has lost its own
    // (#4238). Then no start reads the selection, and it changes only after the
    // rename. A crash in between never leaves the build unknown.
    let bound = crate::installation::bind_installed(target, stage_build)
        .context("Could not record the installed build before restore")?;
    checkpoint("bound")?;
    let old_build = number
        .or(record)
        .or_else(|| crate::unpacked::read_previous_unpacked_build(&stage));
    if let Some(old_build) = old_build {
        crate::installation::note_incoming(target, &previous, old_build)?;
    }
    let managed_name = target.file_name() == Some(std::ffi::OsStr::new("Okilum.AppImage"));
    if managed_name && !(bound && old_build.is_some()) {
        // Without both records the selection could decide for the wrong file.
        // Without a selection the AppImage itself runs, right on either side.
        crate::unpacked::remove_active(target)
            .context("Could not deselect the installed build before restore")?;
    }
    checkpoint("restore")?;
    fs::rename(&previous, target)?;
    if let Err(error) = sync_restored(target, parent) {
        eprintln!("Restored the previous AppImage, but could not sync it: {error}");
    }
    let _ = checkpoint("record");
    if let Some(old_build) = old_build {
        let _ = crate::installation::restore_build_record(target, old_build);
    } else {
        crate::installation::clear_build_records(target);
    }
    // The restored build may be older and bring a launcher that reads only this.
    if crate::unpacked::restore_unpacked_active_from_stage(target, &stage).is_err() {
        let _ = crate::unpacked::remove_active(target);
    }
    let log = stage.join("apply.log");
    if !fs::symlink_metadata(&log).is_ok_and(|m| m.file_type().is_symlink()) {
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&log)
        {
            let _ = writeln!(file, "Explicitly restored previous AppImage");
        }
    }
    Ok(RecoveryOutcome::RestoredPrevious { stage })
}

pub fn restore_previous_update(target: &Path) -> Result<RecoveryOutcome> {
    match recover_internal(target, true, Duration::from_secs(15))? {
        RecoveryOutcome::Ready => restore_completed_previous(target, Duration::from_secs(15)),
        outcome => Ok(outcome),
    }
}

pub(crate) fn has_live_unconfirmed_probe(target: &Path) -> Result<bool> {
    let state_path = apply_state_path(target)?;
    let Some(state) = read_apply_state(&state_path)? else {
        return Ok(false);
    };
    if state.probe_pid == 0 || !process_alive(state.probe_pid, state.probe_start) {
        return Ok(false);
    }
    Ok(!validate_stage_dir(target, &state.stage).is_ok_and(|stage| is_confirmed(&stage)))
}

fn live_recovery_message(target: &Path, stage: &Path, pid: u32, timed_out: bool) -> String {
    let status = if timed_out {
        format!("Okilum update (PID {pid}) timed out before opening a window.")
    } else {
        format!("Okilum update (PID {pid}) has not opened a window yet.")
    };
    let launcher = launcher_path(target);
    let cli_target = if validate_owned_launcher(&launcher).is_ok()
        && fs::symlink_metadata(&launcher).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    {
        launcher
    } else {
        target.to_path_buf()
    };
    format!(
        "{status}\nPrevious version backup: {}\nCLI recovery: {} {RESTORE_FLAG}",
        stage.join("previous.AppImage").display(),
        cli_target.display()
    )
}

fn command_available(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join(name);
        fs::symlink_metadata(&candidate)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

fn prompt_live_recovery(target: &Path, stage: &Path, pid: u32, timed_out: bool) -> bool {
    let message = live_recovery_message(target, stage, pid, timed_out);
    if unsafe { libc::isatty(libc::STDIN_FILENO) == 1 && libc::isatty(libc::STDERR_FILENO) == 1 } {
        let _ = writeln!(
            std::io::stderr(),
            "{message}\nStop it and restore the previous version now? [y/N] "
        );
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_ok() {
            return matches!(line.trim(), "y" | "Y" | "yes" | "YES");
        }
        return false;
    }
    let has_display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    if !has_display {
        return false;
    }
    if command_available("zenity") {
        return Command::new("zenity")
            .args([
                "--question",
                "--title",
                RECOVERY_NOTICE_TITLE,
                "--ok-label",
                "Restore previous version",
                "--cancel-label",
                "Keep waiting",
                "--text",
                &message,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
    }
    if command_available("kdialog") {
        return Command::new("kdialog")
            .args([
                "--title",
                RECOVERY_NOTICE_TITLE,
                "--yes-label",
                "Restore previous version",
                "--no-label",
                "Keep waiting",
                "--yesno",
                &message,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
    }
    if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) && command_available("xmessage") {
        return Command::new("xmessage")
            .args([
                "-center",
                "-title",
                RECOVERY_NOTICE_TITLE,
                "-buttons",
                "Restore previous version:101,Keep waiting:102",
                "-default",
                "Keep waiting",
                &message,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.code() == Some(101));
    }
    if command_available("notify-send") {
        let _ = Command::new("notify-send")
            .args(["-u", "critical", RECOVERY_NOTICE_TITLE, &message])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    false
}

fn offer_live_recovery(
    target: &Path,
    stage: &Path,
    pid: u32,
    timed_out: bool,
) -> Result<RecoveryOutcome> {
    if !prompt_live_recovery(target, stage, pid, timed_out) {
        return Ok(RecoveryOutcome::ProbeStillRunning {
            stage: stage.to_path_buf(),
            previous: stage.join("previous.AppImage"),
            pid,
            timed_out,
        });
    }
    restore_previous_update(target)
}

fn filtered_args_for_relaunch() -> Vec<OsString> {
    let mut out = Vec::new();
    let mut after_double_dash = false;
    let mut skipped_flag = false;
    for arg in std::env::args_os().skip(1) {
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            out.push(arg);
            continue;
        }
        if !after_double_dash && !skipped_flag && arg == RESTORE_FLAG {
            skipped_flag = true;
            continue;
        }
        out.push(arg);
    }
    out
}

fn exec_image(
    target: &Path,
    args: &[OsString],
    rolled_back_stage: Option<&Path>,
    refused: Option<Refusal>,
) -> std::io::Error {
    handoff_command(target, args, rolled_back_stage, refused).exec()
}

/// [`image_command`] plus the refusal this process took out of its own
/// environment (#4235). A restoration is the stronger fact and replaces it.
fn handoff_command(
    target: &Path,
    args: &[OsString],
    rolled_back_stage: Option<&Path>,
    refused: Option<Refusal>,
) -> Command {
    let mut command = image_command(target, args, rolled_back_stage);
    match refused.filter(|_| rolled_back_stage.is_none()) {
        Some(refusal) => command.env(UPDATE_REFUSED_ENV, refusal.code()),
        None => command.env_remove(UPDATE_REFUSED_ENV),
    };
    command
}

/// The command [`exec_image`] replaces this process with. An unpacked runtime
/// gets the environment the AppImage runtime would set, `APPIMAGE` included:
/// the updater, startup recovery and managed-install handling key on it
/// (#3910 F1). Recovery stays loop-free exactly as with the FUSE runtime,
/// which also exported `APPIMAGE` to the relaunched build.
fn image_command(target: &Path, args: &[OsString], rolled_back_stage: Option<&Path>) -> Command {
    if let Ok(Some((binary, appdir))) =
        crate::unpacked::runtime_after_restore(target, rolled_back_stage)
    {
        let mut bundled = format!(
            "{}:{}",
            appdir.join("usr/lib").display(),
            appdir.join("usr/lib/x86_64-linux-gnu").display()
        );
        if let Ok(existing) = std::env::var("LD_LIBRARY_PATH") {
            if !existing.is_empty() {
                bundled.push(':');
                bundled.push_str(&existing);
            }
        }
        let mut command = Command::new(&binary);
        command
            .args(args)
            .env("APPDIR", &appdir)
            .env("LD_LIBRARY_PATH", bundled)
            .env_remove("APPIMAGE_EXTRACT_AND_RUN")
            .env_remove("OKILUM_APPIMAGE_UPDATE_RECEIPT");
        if target.is_absolute() {
            command.env("APPIMAGE", target);
        } else {
            command.env_remove("APPIMAGE");
        }
        if let Some(stage) = rolled_back_stage {
            command.env(ROLLED_BACK_ENV, stage);
        } else {
            command.env_remove(ROLLED_BACK_ENV);
        }
        return command;
    }
    let mut command = Command::new(target);
    command
        .args(args)
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("OKILUM_APPIMAGE_UPDATE_RECEIPT")
        .env("APPIMAGE_EXTRACT_AND_RUN", "1");
    if let Some(stage) = rolled_back_stage {
        command.env(ROLLED_BACK_ENV, stage);
    } else {
        command.env_remove(ROLLED_BACK_ENV);
    }
    command
}

fn resolve_restore_target(path: PathBuf) -> PathBuf {
    use base64::Engine as _;
    use std::os::unix::ffi::OsStringExt;
    if path.file_name() != Some(std::ffi::OsStr::new("previous.AppImage")) {
        return path;
    }
    let Some(stage) = path.parent() else {
        return path;
    };
    let Some(parent) = stage.parent() else {
        return path;
    };
    if !crate::is_private_stage_dir(stage).unwrap_or(false) {
        return path;
    }
    let Ok(bytes) = fs::read(stage.join(crate::STAGE_TARGET_FILE)) else {
        return path;
    };
    let Ok(parsed) = serde_json::from_slice::<crate::StageTarget>(&bytes) else {
        return path;
    };
    let Ok(name_bytes) = base64::engine::general_purpose::STANDARD.decode(&parsed.name_b64) else {
        return path;
    };
    let candidate = parent.join(OsString::from_vec(name_bytes));
    if crate::classify_stage_binding(stage, &candidate) == crate::StageBinding::Owned
        && fs::symlink_metadata(&candidate).is_ok_and(|m| m.is_file())
    {
        candidate
    } else {
        path
    }
}

/// Handle `okilum --restore-previous-update` before single-instance handoff or GPUI startup.
pub fn cli_restore_previous_update() -> Option<i32> {
    let mut after_dd = false;
    let requested = std::env::args_os().skip(1).any(|arg| {
        if !after_dd && arg == "--" {
            after_dd = true;
            return false;
        }
        !after_dd && arg == RESTORE_FLAG
    });
    if !requested {
        return None;
    }
    let target = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .map(resolve_restore_target)
        .or_else(|| {
            let home = std::env::var_os("HOME").map(PathBuf::from)?;
            crate::installation::paths(&home).ok().map(|(img, _)| img)
        });
    let Some(target) = target else {
        let _ = writeln!(
            std::io::stderr(),
            "AppImage path not found; run the AppImage directly with {RESTORE_FLAG}."
        );
        return Some(1);
    };
    let args = filtered_args_for_relaunch();
    match restore_previous_update(&target) {
        Ok(RecoveryOutcome::RestoredPrevious { stage }) => {
            let err = exec_image(&target, &args, Some(&stage), None);
            let _ = writeln!(
                std::io::stderr(),
                "Restored {}, but could not launch it: {err}",
                target.display()
            );
            Some(1)
        }
        Ok(RecoveryOutcome::Unverified) => {
            let error = exec_image(&target, &args, None, None);
            eprintln!("Cannot launch installed AppImage: {error}");
            Some(1)
        }
        Ok(RecoveryOutcome::Ready) => {
            let _ = writeln!(
                std::io::stderr(),
                "No previous AppImage update found to restore."
            );
            Some(1)
        }
        Ok(RecoveryOutcome::HelperActive | RecoveryOutcome::HelperStarting) => {
            let _ = writeln!(
                std::io::stderr(),
                "Another AppImage update operation is active; try again shortly."
            );
            Some(1)
        }
        Ok(RecoveryOutcome::ProbeStillRunning { pid, .. }) => {
            let _ = writeln!(
                std::io::stderr(),
                "Could not stop the pending update process (PID {pid})."
            );
            Some(1)
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "AppImage recovery failed: {error:#}");
            Some(1)
        }
    }
}

/// `exe` runs from `unpacked/<build>` beside `image`, but the installed file is
/// another build: the one that [`exec_image`] selects, so the build started
/// instead never comes here again. The committed record has to say the same. An
/// unconfirmed update has only an incoming one, and records that disagree prove
/// nothing.
fn is_replaced_runtime(image: &Path, exe: &Path) -> bool {
    let running = crate::unpacked::unpacked_root(image)
        .and_then(|root| Ok(fs::canonicalize(root)?))
        .ok()
        .and_then(|root| {
            let build = exe.strip_prefix(root).ok()?.iter().next()?.to_str()?;
            build.parse::<u64>().ok()
        });
    running
        .zip(crate::unpacked::selected_build(image, None))
        .is_some_and(|(running, selected)| {
            running != selected && crate::installation::committed_build(image) == Some(selected)
        })
}

/// Managed AppImage startup entry point: recover interrupted updates, install or
/// hand off to the per-user AppImage, and handle `EACCES` cleanly (#3308, #3309).
/// `refused` is the notice this process took from its environment; a re-executed
/// image gets it again (#4235).
pub fn enter_managed(
    home: &Path,
    source: &Path,
    build: u64,
    refused: Option<Refusal>,
) -> EnterManaged {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let installed = crate::installation::paths(home).ok().map(|(path, _)| path);
    let source_owned = source
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_file() && meta.uid() == unsafe { libc::geteuid() });
    let mut managed = None;
    let mut rolled_back_stage = None;
    for target in [
        Some(source),
        installed.as_deref().filter(|path| *path != source),
    ]
    .into_iter()
    .flatten()
    .filter(|_| source_owned)
    {
        let running_target = target == source;
        if !target.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        // A download without its own transaction has nothing to recover.
        // External self-updates still carry a per-target apply record.
        if installed.as_deref() != Some(target)
            && !apply_state_path(target).is_ok_and(|path| path.symlink_metadata().is_ok())
        {
            continue;
        }
        managed = Some(target);
        let outcome = match recover_internal(target, false, Duration::ZERO) {
            Ok(RecoveryOutcome::ProbeStillRunning {
                stage,
                pid,
                timed_out,
                ..
            }) => match offer_live_recovery(target, &stage, pid, timed_out) {
                // A receipt can arrive while the prompt is open. Use the
                // now-confirmed image instead of installing over it.
                Ok(RecoveryOutcome::Ready) => Ok(RecoveryOutcome::Unverified),
                outcome => outcome,
            },
            other => other,
        };
        let stage = match outcome {
            Ok(RecoveryOutcome::Ready | RecoveryOutcome::HelperActive) => continue,
            Ok(RecoveryOutcome::HelperStarting) => {
                let message = "The AppImage update is still starting";
                recovery_notice(message);
                return EnterManaged::Exit {
                    code: 1,
                    message: message.into(),
                };
            }
            Ok(RecoveryOutcome::Unverified) => {
                if running_target {
                    return EnterManaged::Continue(None);
                }
                let error = exec_image(target, &args, None, refused);
                return EnterManaged::Continue(Some(format!(
                    "Cannot execute installed AppImage {}: {error}; continuing the current image",
                    target.display()
                )));
            }
            Ok(RecoveryOutcome::RestoredPrevious { stage }) => stage,
            Ok(RecoveryOutcome::ProbeStillRunning {
                stage,
                pid,
                timed_out,
                ..
            }) => {
                return EnterManaged::Exit {
                    code: 1,
                    message: live_recovery_message(target, &stage, pid, timed_out),
                };
            }
            Err(error) => {
                return EnterManaged::Continue(Some(format!(
                    "AppImage update recovery error: {error:#}"
                )));
            }
        };
        let notice_stage = (!is_interrupted_stage(&stage)).then_some(stage);
        if !running_target {
            rolled_back_stage = notice_stage;
            break;
        }
        // Launch directly so the failed process cannot stamp its build on the
        // restored image before the previous version has started. If that is
        // impossible, stop: this process is the build that was replaced (#4238).
        let error = exec_image(source, &args, notice_stage.as_deref(), refused);
        return EnterManaged::Exit {
            code: 1,
            message: format!("Cannot launch restored AppImage: {error}"),
        };
    }
    // A launcher of an older build can still start the failed unpacked build
    // after an interrupted rollback. Hand over to the installed one (#4238).
    if installed.as_deref() == Some(source)
        && std::env::current_exe().is_ok_and(|exe| is_replaced_runtime(source, &exe))
    {
        let error = exec_image(source, &args, None, refused);
        return EnterManaged::Exit {
            code: 1,
            message: format!("Cannot launch the installed AppImage: {error}"),
        };
    }
    let managed_before = if rolled_back_stage.is_some() {
        managed
            .and_then(|path| fs::symlink_metadata(path).ok())
            .map(|m| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
    } else {
        None
    };

    let (target, desktop_changed) =
        match crate::installation::install_with_desktop_changed(home, source, build) {
            Ok(installed) => installed,
            Err(error) => {
                return EnterManaged::Continue(Some(format!("AppImage installation: {error:#}")));
            }
        };
    if let Some(before) = managed_before {
        let after = fs::symlink_metadata(&target)
            .ok()
            .map(|m| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()));
        if Some(before) != after {
            rolled_back_stage = None;
        }
    }
    let refresh_caches = desktop_changed || crate::desktop::desktop_mime_cache_stale(home);
    if target == source && rolled_back_stage.is_none() {
        if refresh_caches {
            crate::desktop::refresh_caches_async(home);
        }
        return EnterManaged::Continue(None);
    }
    if desktop_changed {
        crate::desktop::refresh_caches(home);
    } else if refresh_caches {
        crate::desktop::refresh_caches_async(home);
    }
    let error = exec_image(&target, &args, rolled_back_stage.as_deref(), refused);
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        return EnterManaged::Continue(Some(format!(
            "Cannot execute installed AppImage {}: {error}; continuing the current image",
            target.display()
        )));
    }
    EnterManaged::Exit {
        code: 1,
        message: format!("Cannot launch installed AppImage: {error}"),
    }
}

#[cfg(test)]
mod rollback_tests;

#[cfg(test)]
pub(crate) static RECOVERY_SHELL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn shell_test_lock() -> std::sync::MutexGuard<'static, ()> {
    RECOVERY_SHELL_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct ChildGuard(Option<std::process::Child>);
    impl ChildGuard {
        fn new(child: std::process::Child) -> Self {
            Self(Some(child))
        }
        fn id(&self) -> u32 {
            self.0.as_ref().expect("child alive").id()
        }
        fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            self.0.as_mut().expect("child").try_wait()
        }
    }
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn executable(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn write_test_state(
        target: &Path,
        stage: &Path,
        new_sha: &str,
        old_sha: &str,
        phase: &str,
        pid: u32,
        start: u64,
    ) -> PathBuf {
        let state = apply_state_path(target).unwrap();
        let stage_name = stage.file_name().unwrap().to_str().unwrap();
        let body = format!(
            "version=1\nstage={stage_name}\nnew_sha256={new_sha}\nold_sha256={old_sha}\nphase={phase}\nprobe_pid={pid}\nprobe_start={start}\n"
        );
        fs::write(&state, body).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
        state
    }

    fn wait_for_file(path: &Path, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.is_file() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for {}", path.display());
    }

    fn wait_for_exit(pid: u32, expected_start: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !process_alive(pid, expected_start) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn test_release(sha256: &str) -> crate::Release {
        serde_json::from_value(serde_json::json!({
            "schema": 1,
            "platform": "linux-appimage",
            "channel": "beta",
            "build": 5011,
            "version": "0.1.5011",
            "source": "a".repeat(40),
            "filename": crate::IMAGE,
            "sha256": sha256,
            "size": 100,
            "key": format!("okilum/linux/builds/5011/{}", crate::IMAGE),
            "fingerprint": crate::FINGERPRINT,
            "provenance_sha256": "c".repeat(64)
        }))
        .unwrap()
    }

    #[test]
    fn killed_helper_after_rename_recovers_and_launches_previous_via_launcher_and_rust() {
        if crate::tests::run_in_child(concat!(
            "recovery::tests::",
            "killed_helper_after_rename_recovers_and_launches_previous_via_launcher_and_rust"
        )) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let receipt = home.path().join("launched-v1.txt");
        let v1_script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"${{{ROLLED_BACK_ENV}:-}}\" \"$#\" \"$@\" > '{}'\n",
            receipt.display()
        );
        let download = home.path().join("download.AppImage");
        executable(&download, v1_script.as_bytes());
        let image = crate::installation::install(home.path(), &download, 7547).unwrap();
        let (_, command) = crate::installation::paths(home.path()).unwrap();
        let launcher = launcher_path(&image);
        assert_eq!(fs::read_link(&command).unwrap(), launcher);

        // Simulate helper killed right after mv: nlink==1, broken v2 on target,
        // previous.AppImage in private stage, durable apply-state with dead PID.
        let stage = crate::stage_directory(&image).unwrap().keep();
        executable(&stage.join("previous.AppImage"), v1_script.as_bytes());
        let v2_script = b"#!/bin/sh\nexit 42\n";
        executable(&image, v2_script);
        let new_sha = crate::sha(&image).unwrap();
        let old_sha = crate::sha(&stage.join("previous.AppImage")).unwrap();
        fs::write(
            stage.join("expected.json"),
            serde_json::to_vec(&test_release(&new_sha)).unwrap(),
        )
        .unwrap();
        let state = write_test_state(
            &image,
            &stage,
            &new_sha,
            &old_sha,
            "probing",
            999_999_991,
            12345,
        );

        let output = Command::new(&command)
            .args(["--vault", "vault with spaces"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "launcher recovery failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!state.exists(), "apply-state cleared after recovery");
        assert_eq!(fs::read(&image).unwrap(), v1_script.as_bytes());
        assert_eq!(
            fs::read_to_string(&receipt).unwrap(),
            format!("{}\n2\n--vault\nvault with spaces\n", stage.display())
        );

        // Now verify Rust recover_interrupted_at_path also recovers post-rename
        // interrupted updates when nlink==1 and returns an explicit restart prompt.
        let stage2 = crate::stage_directory(&image).unwrap().keep();
        executable(&stage2.join("previous.AppImage"), v1_script.as_bytes());
        executable(&image, v2_script);
        let state2 = write_test_state(&image, &stage2, &new_sha, &old_sha, "applying", 0, 0);
        let err = recover_interrupted_at_path(&image).unwrap_err();
        assert!(
            err.to_string().contains("previous version was restored"),
            "{err:#}"
        );
        assert!(!state2.exists());
        assert_eq!(fs::read(&image).unwrap(), v1_script.as_bytes());
    }

    // Exercise the actual post-rename paths, including the helper gate and lock.
    fn apply_failure(payload: &[u8], build: Option<&[u8]>, fault: &str) -> tempfile::TempDir {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let target = root.join("Okilum.AppImage");
        executable(
            &target,
            b"#!/bin/sh\necho restored >&2\ntouch \"$OUT/launched\"\nexit 23\n",
        );
        let stage = crate::stage_directory(&target).unwrap().keep();
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        executable(&stage.join("new.AppImage"), payload);
        if let Some(build) = build {
            crate::atomic_receipt(&stage.join("expected-build"), build).unwrap();
        }
        executable(
            &root.join("zenity"),
            b"#!/bin/sh\necho \"$*\" > \"$OUT/dialog\"\n",
        );
        executable(
            &root.join("systemd-cat"),
            br#"#!/bin/sh
[ "$FAULT" != offline ] || exit 1
cat > "$OUT/journal"
touch "$OUT/drained"
"#,
        );
        executable(
            &root.join("sync"),
            br#"#!/bin/sh
case "$FAULT:$2" in
    "sync:$OUT/Okilum.AppImage") exit 1 ;;
    "activation:$OUT/unpacked/42") touch "$OUT/activation-failed"; exit 1 ;;
esac
exec /usr/bin/sync "$@"
"#,
        );
        if fault == "activation" {
            // Supply just the type-2 magic for the executable shell fixture.
            executable(
                &root.join("dd"),
                br#"#!/bin/sh
case "$*" in
    *skip=8*) printf 'AI\002' ;;
    *) printf '\177ELF' ;;
esac
"#,
            );
        }
        let lock = crate::update_lock(&target).unwrap();
        let log = File::create(stage.join("apply.log")).unwrap();
        let mut command = crate::helper_command(crate::apply_script());
        command
            .env("OUT", root)
            .env("FAULT", fault)
            .env("DISPLAY", ":test")
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .arg("2147483647")
            .arg(&target)
            .arg(&stage)
            .arg(crate::sha(&stage.join("new.AppImage")).unwrap())
            .arg(crate::sha(&target).unwrap())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        let (mut helper, _) = crate::start_helper(command, lock.as_raw_fd(), false).unwrap();
        drop(lock);
        helper.wait().unwrap();
        assert!(!stage.join("new.AppImage").exists());
        fs::rename(stage, root.join("result")).unwrap();
        dir
    }

    const BROKEN_IMAGE: &[u8] = b"\x7fELF0000AI\x02";

    #[test]
    fn apply_failure_invalid_build_relaunches_previous() {
        let dir = apply_failure(BROKEN_IMAGE, Some(b"bad"), "");
        assert!(dir.path().join("launched").exists());
    }

    #[test]
    fn apply_failure_unpack_relaunches_and_reports_failed_previous() {
        let dir = apply_failure(BROKEN_IMAGE, Some(b"42"), "");
        assert!(dir.path().join("launched").exists());
        let dialog = fs::read_to_string(dir.path().join("dialog")).unwrap();
        assert!(
            dialog.contains("The restored version of Okilum exited during restart (status 23)"),
            "{dialog}"
        );
    }

    #[test]
    fn apply_failure_activation_does_not_start_unsynced_build() {
        let dir = apply_failure(
            br#"#!/bin/sh
mkdir -p usr/bin
printf '#!/bin/sh\ntouch "$OUT/unsafe-launch"\n' > usr/bin/okilum
chmod +x usr/bin/okilum
"#,
            Some(b"42"),
            "activation",
        );
        assert!(dir.path().join("activation-failed").exists());
        assert!(!dir.path().join("unsafe-launch").exists());
        assert!(dir.path().join("launched").exists());
    }

    #[test]
    fn apply_failure_after_receipt_keeps_commit_and_warns() {
        let dir = apply_failure(
            b"#!/bin/sh\ntouch \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\nsleep 1.2\nexit 42\n",
            None,
            "",
        );
        assert!(dir.path().join("result/completed").exists());
        assert!(!dir.path().join("launched").exists());
        assert!(dir.path().join("dialog").exists());
    }

    #[test]
    fn apply_failure_unsafe_backup_warns_without_launching() {
        let dir = apply_failure(
            b"#!/bin/sh\nrm \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/previous.AppImage\"\nexit 42\n",
            None,
            "",
        );
        assert!(!dir.path().join("launched").exists());
        assert!(dir.path().join("dialog").exists());
    }

    #[test]
    fn apply_failure_sync_after_swap_warns() {
        let dir = apply_failure(BROKEN_IMAGE, None, "sync");
        assert_eq!(
            fs::read(dir.path().join("Okilum.AppImage")).unwrap(),
            BROKEN_IMAGE
        );
        assert!(dir.path().join("dialog").exists());
    }

    #[test]
    fn apply_failure_journal_mirrors_stderr_and_survives_disconnect() {
        for fault in ["", "offline"] {
            let dir = apply_failure(b"#!/bin/sh\necho probe-error >&2\nexit 42\n", None, fault);
            let root = dir.path();
            let mut paths = vec![root.join("result/apply.log")];
            if fault.is_empty() {
                wait_for_file(&root.join("drained"), Duration::from_secs(3));
                paths.push(root.join("journal"));
            }
            for path in paths {
                let log = fs::read_to_string(path).unwrap();
                for message in ["probe-error", "restoring previous AppImage", "restored"] {
                    assert!(log.contains(message), "{message} missing from {log}");
                }
            }
        }
    }

    mod refusal_tests;

    // Exercise pre-swap refusal paths (#4088) through the real APPLY script,
    // gate, lock, and journal mirror.
    fn apply_pre_swap_refusal(
        current_image: &[u8],
        fault: &str,
        mutate: impl FnOnce(&Path, &Path),
    ) -> (tempfile::TempDir, PathBuf) {
        apply_pre_swap_refusal_with(crate::apply_script(), current_image, fault, mutate)
    }

    fn apply_pre_swap_refusal_with(
        script: &str,
        current_image: &[u8],
        fault: &str,
        mutate: impl FnOnce(&Path, &Path),
    ) -> (tempfile::TempDir, PathBuf) {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let target = root.join("Okilum.AppImage");
        executable(&target, current_image);
        let stage = crate::stage_directory(&target).unwrap().keep();
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        executable(&stage.join("new.AppImage"), b"#!/bin/sh\nexit 0\n");
        let new_sha = crate::sha(&stage.join("new.AppImage")).unwrap();
        let old_sha = crate::sha(&target).unwrap();
        executable(
            &root.join("zenity"),
            b"#!/bin/sh\necho \"$*\" > \"$OUT/dialog\"\n",
        );
        executable(
            &root.join("systemd-cat"),
            br#"#!/bin/sh
printf '%s\n' "$*" > "$OUT/journal-args"
case $FAULT in *offline*) touch "$OUT/drained"; exit 1 ;; esac
cat > "$OUT/journal"
touch "$OUT/drained"
"#,
        );
        executable(
            &root.join("sync"),
            br#"#!/bin/sh
case "$FAULT:$2" in
    *state-sync*:*/apply-state.tmp)
        # Like the real tool; the pause lets a mirror with no output left quit.
        echo "sync: no space left" >&2
        sleep 0.3
        exit 1
        ;;
esac
exec /usr/bin/sync "$@"
"#,
        );
        if fault.starts_with("signal ") {
            // Session end stops the checksum tool as well as the helper.
            executable(
                &root.join("sha256sum"),
                b"#!/bin/sh\n[ ! -e \"$OUT/hashing\" ] || exec /usr/bin/sha256sum\ntouch \"$OUT/hashing\"\nsleep 0.5\nexit 143\n",
            );
        }
        executable(
            &root.join("mv"),
            br#"#!/bin/sh
if [ "$FAULT" = mv ]; then
    for arg do
        case $arg in
            "$OUT/Okilum.AppImage") exit 1 ;;
        esac
    done
fi
exec /usr/bin/mv "$@"
"#,
        );
        mutate(root, &stage);
        let lock = crate::update_lock(&target).unwrap();
        let mut log = File::create(stage.join("apply.log")).unwrap();
        if fault.contains("log-full") {
            // Every write fails with ENOSPC; apply.log itself stays empty.
            log = fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap();
        }
        let mut command = crate::helper_command(script);
        command
            .env("OUT", root)
            .env("FAULT", fault)
            .env("DISPLAY", ":test")
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .arg("2147483647")
            .arg(&target)
            .arg(&stage)
            .arg(&new_sha)
            .arg(&old_sha)
            .args(["--vault", "path with spaces"])
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        let (mut helper, _) = crate::start_helper(command, lock.as_raw_fd(), false).unwrap();
        drop(lock);
        if let Some(signal) = fault.strip_prefix("signal ") {
            wait_for_file(&root.join("hashing"), Duration::from_secs(5));
            let signal = signal.parse().unwrap();
            assert_eq!(unsafe { libc::kill(helper.id() as i32, signal) }, 0);
        }
        let status = helper.wait().unwrap();
        assert!(!status.success(), "pre-swap refusal must exit non-zero");
        wait_for_file(&root.join("drained"), Duration::from_secs(3));
        (dir, stage)
    }

    const HEALTHY_CURRENT_IMAGE: &[u8] = br#"#!/bin/sh
fd9=closed
if test -e /proc/$$/fd/9; then fd9=present; fi
printf '%s|%s|%s|%s\n' "${OKILUM_APPIMAGE_ROLLED_BACK:-}" "$fd9" "$1" "$2" > "$OUT/launched"
exec >/dev/null 2>&1
sleep 3
"#;

    fn assert_pre_swap_relaunched_and_logged(dir: &Path, stage: &Path, expected_reason: &str) {
        let target = dir.join("Okilum.AppImage");
        assert_eq!(fs::read(&target).unwrap(), HEALTHY_CURRENT_IMAGE);
        assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
        assert!(!stage.join("previous.AppImage").exists());
        assert!(
            !dir.join("dialog").exists(),
            "healthy relaunch must not warn"
        );
        let launched = fs::read_to_string(dir.join("launched")).unwrap();
        assert_eq!(
            launched,
            // Nothing was restored: the installed file never changed.
            "|closed|--vault|path with spaces\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("journal-args")).unwrap().trim(),
            "-t okilum-appimage-update"
        );
        for path in [stage.join("apply.log"), dir.join("journal")] {
            let log = fs::read_to_string(&path).unwrap();
            assert!(
                log.contains(expected_reason),
                "{expected_reason:?} missing from {}: {log}",
                path.display()
            );
        }
    }

    #[test]
    fn apply_pre_swap_new_checksum_mismatch_relaunches_current_and_logs() {
        let (dir, stage) = apply_pre_swap_refusal(HEALTHY_CURRENT_IMAGE, "", |_root, stage| {
            fs::write(stage.join("new.AppImage"), b"tampered").unwrap();
        });
        assert_pre_swap_relaunched_and_logged(
            dir.path(),
            &stage,
            "Staged AppImage checksum mismatch",
        );
    }

    #[test]
    fn apply_pre_swap_missing_staged_image_relaunches_current_and_logs() {
        let (dir, stage) = apply_pre_swap_refusal(HEALTHY_CURRENT_IMAGE, "", |_root, stage| {
            fs::remove_file(stage.join("new.AppImage")).unwrap();
        });
        assert_pre_swap_relaunched_and_logged(dir.path(), &stage, "Staged AppImage missing");
    }

    #[test]
    fn apply_pre_swap_state_write_failure_relaunches_current_and_logs() {
        let (dir, stage) =
            apply_pre_swap_refusal(HEALTHY_CURRENT_IMAGE, "state-sync", |_root, _stage| {});
        assert!(!apply_state_path(&dir.path().join("Okilum.AppImage"))
            .unwrap()
            .exists());
        assert_pre_swap_relaunched_and_logged(dir.path(), &stage, "Could not write apply state");
    }

    #[test]
    fn apply_pre_swap_mv_failure_relaunches_current_and_logs() {
        let (dir, stage) = apply_pre_swap_refusal(HEALTHY_CURRENT_IMAGE, "mv", |_root, _stage| {});
        assert!(!apply_state_path(&dir.path().join("Okilum.AppImage"))
            .unwrap()
            .exists());
        assert_pre_swap_relaunched_and_logged(dir.path(), &stage, "Could not replace AppImage");
    }

    #[test]
    fn apply_pre_swap_unsafe_apply_state_relaunches_current_and_logs() {
        let (dir, stage) = apply_pre_swap_refusal(HEALTHY_CURRENT_IMAGE, "", |root, _stage| {
            let state = apply_state_path(&root.join("Okilum.AppImage")).unwrap();
            fs::write(&state, b"foreign").unwrap();
            fs::set_permissions(&state, fs::Permissions::from_mode(0o644)).unwrap();
        });
        let state = apply_state_path(&dir.path().join("Okilum.AppImage")).unwrap();
        assert_eq!(fs::read(&state).unwrap(), b"foreign");
        assert_pre_swap_relaunched_and_logged(dir.path(), &stage, "Unsafe apply state");
    }

    #[test]
    fn apply_pre_swap_unsafe_staged_link_relaunches_current_and_logs() {
        let (dir, stage) = apply_pre_swap_refusal(HEALTHY_CURRENT_IMAGE, "", |root, stage| {
            let other = root.join("other.AppImage");
            executable(&other, b"#!/bin/sh\nexit 0\n");
            fs::remove_file(stage.join("new.AppImage")).unwrap();
            std::os::unix::fs::symlink(&other, stage.join("new.AppImage")).unwrap();
        });
        assert_pre_swap_relaunched_and_logged(dir.path(), &stage, "Unsafe link");
    }

    #[test]
    fn apply_pre_swap_original_changed_warns_without_launching_and_logs() {
        for (same_inode, expected_reason) in [
            (false, "Original changed"),
            (true, "Original AppImage checksum mismatch"),
        ] {
            let (dir, stage) = apply_pre_swap_refusal(HEALTHY_CURRENT_IMAGE, "", |root, _stage| {
                let target = root.join("Okilum.AppImage");
                let external = b"#!/bin/sh\ntouch \"$OUT/launched\"\n";
                if same_inode {
                    fs::write(&target, external).unwrap();
                } else {
                    let replacement = root.join("external.AppImage");
                    executable(&replacement, external);
                    fs::rename(&replacement, &target).unwrap();
                }
            });
            let root = dir.path();
            assert!(!root.join("launched").exists());
            let dialog = fs::read_to_string(root.join("dialog")).unwrap();
            assert!(dialog.contains("Download Okilum again"), "{dialog}");
            assert!(!dialog.contains("Open Okilum again"), "{dialog}");
            assert!(dialog.contains(expected_reason), "{dialog}");
            assert_eq!(
                fs::read_to_string(root.join("journal-args"))
                    .unwrap()
                    .trim(),
                "-t okilum-appimage-update"
            );
            for path in [stage.join("apply.log"), root.join("journal")] {
                let log = fs::read_to_string(&path).unwrap();
                assert!(
                    log.contains(expected_reason),
                    "{expected_reason:?} missing from {}: {log}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn apply_pre_swap_refusal_shows_dialog_if_relaunch_exits() {
        let failing_current = b"#!/bin/sh\ntouch \"$OUT/launched\"\nexit 23\n";
        let (dir, stage) = apply_pre_swap_refusal(failing_current, "", |_root, stage| {
            fs::write(stage.join("new.AppImage"), b"tampered").unwrap();
        });
        let root = dir.path();
        assert!(root.join("launched").exists());
        assert!(root.join("dialog").exists());
        for path in [stage.join("apply.log"), root.join("journal")] {
            let log = fs::read_to_string(&path).unwrap();
            assert!(
                log.contains("Staged AppImage checksum mismatch"),
                "reason missing from {}: {log}",
                path.display()
            );
            assert!(
                log.contains("exited during restart (status 23)"),
                "exit notice missing from {}: {log}",
                path.display()
            );
        }
    }

    fn tamper_staged_image(_root: &Path, stage: &Path) {
        fs::write(stage.join("new.AppImage"), b"tampered").unwrap();
    }

    #[test]
    fn apply_pre_swap_late_relaunch_exit_shows_dialog_promptly() {
        let started = Instant::now();
        let (dir, stage) =
            apply_pre_swap_refusal(b"#!/bin/sh\nsleep 3\nexit 23\n", "", tamper_staged_image);
        // Well before the 15 s watch ends.
        assert!(started.elapsed() < Duration::from_secs(10));
        let dialog = fs::read_to_string(dir.path().join("dialog")).unwrap();
        for text in [
            "The installed version of Okilum exited during restart (status 23)",
            "Staged AppImage checksum mismatch",
            "Open Okilum again to recover",
            &format!("Update log: {}/apply.log", stage.display()),
        ] {
            assert!(dialog.contains(text), "{text:?} missing from {dialog}");
        }
    }

    #[test]
    fn apply_pre_swap_healthy_relaunch_outlives_the_watch_without_dialog() {
        let script = crate::apply_script();
        assert!(script.contains("restored_polls=30"));
        let script = script.replace("restored_polls=30", "restored_polls=2");
        let (dir, _stage) = apply_pre_swap_refusal_with(
            &script,
            b"#!/bin/sh\necho $$ > \"$OUT/pid\"\nexec sleep 30 >/dev/null 2>&1\n",
            "",
            tamper_staged_image,
        );
        let pid: u32 = fs::read_to_string(dir.path().join("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let start = proc_stat_info_in(Path::new("/proc"), pid).map(|info| info.2);
        let alive = start.is_some_and(|start| process_alive(pid, start));
        if let Some(start) = start {
            stop_probe_tree(pid, start);
        }
        assert!(alive, "the helper must leave a healthy app running");
        assert!(!dir.path().join("dialog").exists());
    }

    /// The user quits within the watch, after the running app has taken the
    /// update lock and pruned the old stage as a following update does.
    #[test]
    fn apply_pre_swap_user_quit_during_watch_is_silent_and_lock_is_free() {
        let (dir, stage) = apply_pre_swap_refusal(
            br#"#!/bin/sh
sleep 1
flock -n "$OUT/.Okilum.AppImage.update-lock" rm -rf -- "$OUT"/.okilum-update-* &&
    touch "$OUT/next-update"
exit 0
"#,
            "",
            tamper_staged_image,
        );
        assert!(dir.path().join("next-update").exists());
        assert!(!stage.exists());
        assert!(!dir.path().join("dialog").exists());
    }

    #[test]
    fn apply_pre_swap_unwritable_log_puts_the_reason_in_the_dialog() {
        let (dir, stage) =
            apply_pre_swap_refusal(b"#!/bin/sh\nexit 1\n", "log-full", tamper_staged_image);
        assert_eq!(fs::read(stage.join("apply.log")).unwrap(), b"");
        let dialog = fs::read_to_string(dir.path().join("dialog")).unwrap();
        for text in [
            "exited during restart (status 1)",
            "Staged AppImage checksum mismatch",
            "The update log is not available",
        ] {
            assert!(dialog.contains(text), "{text:?} missing from {dialog}");
        }
        assert!(!dialog.contains("apply.log"), "{dialog}");
        let journal = fs::read_to_string(dir.path().join("journal")).unwrap();
        assert!(
            journal.contains("Staged AppImage checksum mismatch"),
            "{journal}"
        );
    }

    /// A file replaced, removed, linked or made unreadable after the swap is
    /// as unverified as one changed before it.
    #[test]
    fn apply_failure_external_change_after_swap_advises_a_new_download() {
        for change in [
            "printf other > \"$OUT/other\"; mv \"$OUT/other\" \"$T\"",
            "rm \"$T\"",
            "mv \"$T\" \"$OUT/moved\"; ln -s \"$OUT/moved\" \"$T\"",
            "chmod 000 \"$T\"",
        ] {
            if change.starts_with("chmod") && unsafe { libc::geteuid() } == 0 {
                continue; // root reads it anyway
            }
            let payload = format!("#!/bin/sh\nT=$OUT/Okilum.AppImage\n{change}\nexit 42\n");
            let dir = apply_failure(payload.as_bytes(), None, "");
            assert!(!dir.path().join("launched").exists(), "{change}");
            let dialog = fs::read_to_string(dir.path().join("dialog")).unwrap();
            assert!(
                dialog.contains("Download Okilum again"),
                "{change}: {dialog}"
            );
            assert!(!dialog.contains("Open Okilum again"), "{change}: {dialog}");
        }
    }

    #[test]
    fn apply_pre_swap_missing_or_linked_target_advises_a_new_download() {
        for link in [false, true] {
            let (dir, _stage) =
                apply_pre_swap_refusal(HEALTHY_CURRENT_IMAGE, "", |root, _stage| {
                    let target = root.join("Okilum.AppImage");
                    let moved = root.join("moved");
                    fs::rename(&target, &moved).unwrap();
                    if link {
                        symlink(&moved, &target).unwrap();
                    }
                });
            assert!(!dir.path().join("launched").exists());
            let dialog = fs::read_to_string(dir.path().join("dialog")).unwrap();
            assert!(dialog.contains("Download Okilum again"), "{dialog}");
        }
    }

    #[test]
    fn apply_pre_swap_session_end_stops_without_relaunch_or_dialog() {
        for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            let (dir, stage) = apply_pre_swap_refusal(
                HEALTHY_CURRENT_IMAGE,
                &format!("signal {signal}"),
                |_, _| {},
            );
            let root = dir.path();
            assert!(
                !root.join("launched").exists(),
                "signal {signal}: relaunched"
            );
            assert!(!root.join("dialog").exists(), "signal {signal}: dialog");
            let target = root.join("Okilum.AppImage");
            assert_eq!(fs::read(&target).unwrap(), HEALTHY_CURRENT_IMAGE);
            assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
            assert!(!stage.join("previous.AppImage").exists());
            assert!(!apply_state_path(&target).unwrap().exists());
            drop(crate::update_lock(&target).expect("lock released"));
        }
    }

    /// Another update rewrites the active record while the build is chosen. The
    /// choice stands, and it was made while the update lock was held.
    const RACING_STAT: &[u8] = br#"#!/bin/sh
/usr/bin/stat "$@"
if flock -n "$DATA/.Okilum.AppImage.update-lock" true; then touch "$OUT/unlocked"; fi
printf '%s\n' 456 > "$DATA/.unpacked-active"
"#;

    /// Processes other than this one with a file under `root` open.
    fn holders_of(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for process in fs::read_dir("/proc").unwrap().flatten() {
            if process.file_name().to_str() == Some(&std::process::id().to_string()) {
                continue;
            }
            let Ok(fds) = fs::read_dir(process.path().join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if fs::read_link(fd.path()).is_ok_and(|path| path.starts_with(root)) {
                    found.push(fd.path());
                }
            }
        }
        found
    }

    /// Journal disconnected and log disk full at once: the helper still
    /// relaunches and reports, the app keeps a usable stderr, and the pipe's
    /// reader leaves with its writers.
    #[test]
    fn apply_pre_swap_survives_losing_every_output() {
        for (fault, reason) in [
            ("offline log-full", "Staged AppImage checksum mismatch"),
            ("offline log-full state-sync", "Could not write apply state"),
        ] {
            let (dir, _stage) = apply_pre_swap_refusal(
                br#"#!/bin/sh
touch "$OUT/launched"
grep SigIgn /proc/$$/status > "$OUT/signals"
sleep 1
echo first >&2
sleep 0.3
echo second >&2
flock -n "$OUT/.Okilum.AppImage.update-lock" touch "$OUT/lock-free"
exit 23
"#,
                fault,
                |root, stage| {
                    if !fault.contains("state-sync") {
                        tamper_staged_image(root, stage);
                    }
                },
            );
            let root = dir.path();
            assert!(root.join("launched").exists(), "{fault}: no relaunch");
            let dialog = fs::read_to_string(root.join("dialog"))
                .unwrap_or_else(|error| panic!("{fault}: no dialog: {error}"));
            // 23, not 141: the app survived writing to stderr too.
            assert!(dialog.contains("(status 23)"), "{fault}: {dialog}");
            assert!(dialog.contains(reason), "{fault}: {dialog}");
            assert!(root.join("lock-free").exists(), "{fault}: lock held");
            let signals = fs::read_to_string(root.join("signals")).unwrap();
            let ignored =
                u64::from_str_radix(signals.split_whitespace().nth(1).unwrap(), 16).unwrap();
            assert_eq!(ignored & (1 << (libc::SIGPIPE - 1)), 0, "{signals}");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !holders_of(root).is_empty() {
                assert!(Instant::now() < deadline, "{:?}", holders_of(root));
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    /// Managed install of build 123 whose active unpacked build is `active`.
    /// The staged file is refused. Returns what was launched.
    fn refuse_with_unpacked(active: u64, racing: bool) -> String {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let target = root.join("Okilum.AppImage");
        executable(&target, b"#!/bin/sh\necho image >> \"$OUT/ran\"\n");
        crate::installation::write_build_record(&root.join(".appimage-build"), 123, &target)
            .unwrap();
        let tree = crate::unpacked::version_dir(&target, active).unwrap();
        executable(
            &crate::unpacked::runtime_binary(&tree),
            format!("#!/bin/sh\necho unpacked-{active} >> \"$OUT/ran\"\n").as_bytes(),
        );
        crate::unpacked::write_active_record(&target, active).unwrap();
        let stage = crate::stage_directory(&target).unwrap().keep();
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        let new = stage.join("new.AppImage");
        executable(&new, b"#!/bin/sh\nexit 42\n");
        let new_sha = crate::sha(&new).unwrap();
        fs::write(&new, b"tampered").unwrap();
        if racing {
            // Its own proof: the selection is about to name another build.
            crate::unpacked::seal_tree(&tree, active).unwrap();
            let tree = crate::unpacked::version_dir(&target, 456).unwrap();
            executable(
                &crate::unpacked::runtime_binary(&tree),
                b"#!/bin/sh\necho unpacked-456 >> \"$OUT/ran\"\n",
            );
            executable(&root.join("stat"), RACING_STAT);
        }
        let lock = crate::update_lock(&target).unwrap();
        let log = File::create(stage.join("apply.log")).unwrap();
        let mut command = crate::helper_command(crate::apply_script());
        command
            .env("OUT", root)
            .env("DATA", root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .arg("2147483647")
            .arg(&target)
            .arg(&stage)
            .arg(new_sha)
            .arg(crate::sha(&target).unwrap())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        let (mut helper, _) = crate::start_helper(command, lock.as_raw_fd(), false).unwrap();
        drop(lock);
        helper.wait().unwrap();
        assert!(!root.join("unlocked").exists(), "selected without the lock");
        // The refusal reads the selection and never changes it.
        assert_eq!(
            crate::unpacked::read_active_build(&target).unwrap(),
            Some(if racing { 456 } else { active })
        );
        fs::read_to_string(root.join("ran")).unwrap_or_else(|error| {
            let log = fs::read_to_string(stage.join("apply.log")).unwrap();
            panic!("nothing launched: {error}: {log}")
        })
    }

    #[test]
    fn apply_pre_swap_refusal_runs_only_an_unpacked_build_of_the_verified_image() {
        // 456 does not belong to the verified build 123.
        assert_eq!(refuse_with_unpacked(456, false), "image\n");
        assert_eq!(refuse_with_unpacked(123, false), "unpacked-123\n");
        // Selected once, under the lock.
        assert_eq!(refuse_with_unpacked(123, true), "unpacked-123\n");
    }

    /// Refusal, then a successful retry, then a real rollback, all armed by an
    /// app that still has an earlier rollback notice in its environment.
    #[test]
    fn apply_reports_a_restoration_only_after_a_real_rollback() {
        if crate::tests::run_in_child(
            "recovery::tests::apply_reports_a_restoration_only_after_a_real_rollback",
        ) {
            return;
        }
        use std::os::fd::AsRawFd;
        const TEST: &str =
            "recovery::tests::apply_reports_a_restoration_only_after_a_real_rollback";
        const CASE: &str = "OKILUM_TEST_ROLLED_BACK_CASE";
        if std::env::var_os(CASE).is_none() {
            let out = Command::new(std::env::current_exe().unwrap())
                .args([TEST, "--exact", "--nocapture"])
                .env(CASE, "1")
                .env(ROLLED_BACK_ENV, "/earlier/stage")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let target = root.join("Okilum.AppImage");
        let image = |name: &str, after: &str| {
            format!(
                "#!/bin/sh\nprintf '{name}|%s\\n' \"${{{ROLLED_BACK_ENV}:-}}\" > \"$OUT/seen\"\n{after}\n"
            )
        };
        let confirm = "touch \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"";
        executable(&target, image("v1", "exit 0").as_bytes());
        let apply = |payload: String, tamper: bool| {
            let stage = crate::stage_directory(&target).unwrap().keep();
            fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
            let new = stage.join("new.AppImage");
            executable(&new, payload.as_bytes());
            let new_sha = crate::sha(&new).unwrap();
            if tamper {
                fs::write(&new, b"tampered").unwrap();
            }
            let lock = crate::update_lock(&target).unwrap();
            let log = File::create(stage.join("apply.log")).unwrap();
            let mut command = crate::helper_command(crate::apply_script());
            command
                .env("OUT", root)
                .arg("2147483647")
                .arg(&target)
                .arg(&stage)
                .arg(new_sha)
                .arg(crate::sha(&target).unwrap())
                .stdout(log.try_clone().unwrap())
                .stderr(log);
            let (mut helper, _) = crate::start_helper(command, lock.as_raw_fd(), false).unwrap();
            drop(lock);
            helper.wait().unwrap();
            (stage, fs::read_to_string(root.join("seen")).unwrap())
        };
        assert_eq!(apply(image("v2", confirm), true).1, "v1|\n");
        assert_eq!(apply(image("v2", confirm), false).1, "v2|\n");
        let (stage, seen) = apply(image("v3", "exit 42"), false);
        assert_eq!(seen, format!("v2|{}\n", stage.display()));
    }

    #[test]
    fn apply_early_exit_restores_and_relaunches_previous_automatically() {
        if crate::tests::run_in_child(
            "recovery::tests::apply_early_exit_restores_and_relaunches_previous_automatically",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum with spaces.AppImage");
        let launched = dir.path().join("relaunch-v1.txt");
        let v1_script = format!(
            "#!/bin/sh\n\
             fd9='present'\n\
             if ! (exec 9<&-) 2>/dev/null; then fd9='closed'; fi\n\
             printf '%s|%s|%s|%s|%s\\n' \"${{{ROLLED_BACK_ENV}:-}}\" \"${{OKILUM_APPIMAGE_UPDATE_RECEIPT:-}}\" \"$1\" \"$2\" \"$3\" > '{}'\n",
            launched.display()
        );
        executable(&target, v1_script.as_bytes());
        let stage = crate::stage_directory(&target).unwrap().keep();
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        let v2_script = b"#!/bin/sh\nexit 42\n";
        executable(&stage.join("new.AppImage"), v2_script);
        let old_sha = crate::sha(&target).unwrap();
        let new_sha = crate::sha(&stage.join("new.AppImage")).unwrap();
        let lock = crate::update_lock(&target).unwrap();
        use std::os::fd::AsRawFd;
        let log_path = stage.join("apply.log");
        let log = File::create(&log_path).unwrap();
        let mut command = crate::helper_command(crate::apply_script());
        command
            .arg("2147483647")
            .arg(&target)
            .arg(&stage)
            .arg(&new_sha)
            .arg(&old_sha)
            .args(["--vault", "path with spaces"])
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        let (mut helper, _) = crate::start_helper(command, lock.as_raw_fd(), false).unwrap();
        drop(lock);
        let status = helper.wait().unwrap();
        let log_text = fs::read_to_string(&log_path).unwrap();
        assert!(status.success(), "{status}: {log_text}");
        assert!(
            log_text.contains("restoring previous AppImage"),
            "{log_text}"
        );
        assert_eq!(fs::read(&target).unwrap(), v1_script.as_bytes());
        assert!(!apply_state_path(&target).unwrap().exists());
        wait_for_file(&launched, Duration::from_secs(5));
        let launched_text = fs::read_to_string(&launched).unwrap();
        assert!(
            launched_text.starts_with(&format!("{}|", stage.display())),
            "{launched_text}"
        );
        assert!(launched_text.contains("|--vault|path with spaces"));
    }

    #[test]
    fn apply_timeout_and_live_probe_offer_way_back_and_restore_on_choice() {
        if crate::tests::run_in_child(
            "recovery::tests::apply_timeout_and_live_probe_offer_way_back_and_restore_on_choice",
        ) {
            return;
        }
        // Part 1: user clicks Keep waiting on timeout -> live probe & backup stay,
        // phase=timed_out written, lock released; then launcher prompts and restores.
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum.AppImage");
        let v1_marker = dir.path().join("v1-restored.txt");
        let v1_script = format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"${{{ROLLED_BACK_ENV}:-}}\" \"$*\" > '{}'\n",
            v1_marker.display()
        );
        executable(&target, v1_script.as_bytes());
        let launcher = launcher_path(&target);
        write_launcher(&launcher, &target).unwrap();
        let stage = crate::stage_directory(&target).unwrap().keep();
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        let probe_pid_file = stage.join("probe.pid");
        let v2_stuck = format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
            probe_pid_file.display()
        );
        executable(&stage.join("new.AppImage"), v2_stuck.as_bytes());
        let old_sha = crate::sha(&target).unwrap();
        let new_sha = crate::sha(&stage.join("new.AppImage")).unwrap();

        let fake_bin = dir.path().join("fake-bin");
        fs::create_dir(&fake_bin).unwrap();
        let zenity_log = dir.path().join("zenity-calls.log");
        let zenity_mode = dir.path().join("zenity-mode");
        fs::write(&zenity_mode, "wait").unwrap();
        let zenity_script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nmode=$(cat '{}')\ntest \"$mode\" = restore\n",
            zenity_log.display(),
            zenity_mode.display()
        );
        executable(&fake_bin.join("zenity"), zenity_script.as_bytes());
        let path_env = format!(
            "{}:{}",
            fake_bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );

        let apply = crate::apply_script();
        assert!(apply.contains("test \"$n\" -le 60"));
        let fast_apply = apply
            .replace("test \"$n\" -le 60", "test \"$n\" -le 2")
            .replace("sleep 1", "sleep 0.05");
        let lock = crate::update_lock(&target).unwrap();
        use std::os::fd::AsRawFd;
        let log_path = stage.join("apply.log");
        let log = File::create(&log_path).unwrap();
        let mut command = crate::helper_command(&fast_apply);
        command
            .env("DISPLAY", "okilum-test-display")
            .env_remove("WAYLAND_DISPLAY")
            .env("PATH", &path_env)
            .arg("2147483647")
            .arg(&target)
            .arg(&stage)
            .arg(&new_sha)
            .arg(&old_sha)
            .args(["--vault", "v"])
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        let (mut helper, _) = crate::start_helper(command, lock.as_raw_fd(), false).unwrap();
        drop(lock);
        let status = helper.wait().unwrap();
        assert!(
            !status.success(),
            "timeout with keep-waiting exits non-zero"
        );

        let probe_pid: u32 = fs::read_to_string(&probe_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let probe_start = proc_stat_info_in(Path::new("/proc"), probe_pid)
            .expect("stuck probe still running")
            .2;
        struct PidCleanup(u32, u64);
        impl Drop for PidCleanup {
            fn drop(&mut self) {
                stop_probe_tree(self.0, self.1);
            }
        }
        let _probe_guard = PidCleanup(probe_pid, probe_start);

        let state_path = apply_state_path(&target).unwrap();
        let parsed = read_apply_state(&state_path).unwrap().unwrap();
        assert_eq!(parsed.phase, ApplyPhase::TimedOut);
        assert_eq!(parsed.probe_pid, probe_pid);
        assert_eq!(parsed.probe_start, probe_start);
        assert!(stage.join("previous.AppImage").is_file());
        // Helper released lock on timeout so recovery isn't blocked.
        drop(crate::update_lock(&target).expect("lock released on timeout"));

        // Launching via okilum-launch while zenity says "wait" keeps probe alive.
        let keep = Command::new(&launcher)
            .env("DISPLAY", "okilum-test-display")
            .env_remove("WAYLAND_DISPLAY")
            .env("PATH", &path_env)
            .output()
            .unwrap();
        assert!(!keep.status.success());
        assert!(process_alive(probe_pid, probe_start));
        assert_eq!(fs::read(&target).unwrap(), v2_stuck.as_bytes());

        // When only notify-send is available in PATH (with no zenity/kdialog/xmessage),
        // launcher notifies with the recovery command and backup path without killing the live probe.
        let notify_bin = dir.path().join("notify-bin");
        fs::create_dir(&notify_bin).unwrap();
        for tool in [
            "sh",
            "cat",
            "sleep",
            "id",
            "stat",
            "sha256sum",
            "base64",
            "flock",
            "rm",
            "mv",
            "sync",
            "dirname",
        ] {
            for bin_dir in ["/bin", "/usr/bin"] {
                let candidate = Path::new(bin_dir).join(tool);
                if candidate.exists() && !notify_bin.join(tool).exists() {
                    symlink(&candidate, notify_bin.join(tool)).unwrap();
                    break;
                }
            }
        }
        let notify_log = dir.path().join("notify-calls.log");
        executable(
            &notify_bin.join("notify-send"),
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
                notify_log.display()
            )
            .as_bytes(),
        );
        let notify_only = Command::new(&launcher)
            .env("DISPLAY", "okilum-test-display")
            .env_remove("WAYLAND_DISPLAY")
            .env("PATH", &notify_bin)
            .output()
            .unwrap();
        assert!(!notify_only.status.success());
        assert!(process_alive(probe_pid, probe_start));
        assert!(stage.join("previous.AppImage").is_file());
        let notify_text = fs::read_to_string(&notify_log).unwrap();
        assert!(
            notify_text.contains("Okilum update did not open"),
            "{notify_text}"
        );
        assert!(
            notify_text.contains("--restore-previous-update"),
            "{notify_text}"
        );
        assert!(
            notify_text.contains(&launcher.to_string_lossy().to_string()),
            "{notify_text}"
        );

        // Switching zenity to "restore" stops the live probe, restores v1, and launches it.
        fs::write(&zenity_mode, "restore").unwrap();
        let restored = Command::new(&launcher)
            .env("DISPLAY", "okilum-test-display")
            .env_remove("WAYLAND_DISPLAY")
            .env("PATH", &path_env)
            .args(["--note", "Recovered.md"])
            .output()
            .unwrap();
        assert!(
            restored.status.success(),
            "{}",
            String::from_utf8_lossy(&restored.stderr)
        );
        assert!(wait_for_exit(
            probe_pid,
            probe_start,
            Duration::from_secs(5)
        ));
        assert!(!state_path.exists());
        assert_eq!(fs::read(&target).unwrap(), v1_script.as_bytes());
        assert_eq!(
            fs::read_to_string(&v1_marker).unwrap(),
            format!("{}|--note Recovered.md\n", stage.display())
        );
        assert!(fs::read_to_string(&zenity_log)
            .unwrap()
            .contains("Restore previous version"));

        // Part 2: APPLY timeout directly restores & relaunches when zenity returns restore.
        let _ = fs::remove_file(&v1_marker);
        let stage2 = crate::stage_directory(&target).unwrap().keep();
        fs::hard_link(&target, stage2.join("previous.AppImage")).unwrap();
        let probe_pid2_file = stage2.join("probe.pid");
        let v2_stuck2 = format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
            probe_pid2_file.display()
        );
        executable(&stage2.join("new.AppImage"), v2_stuck2.as_bytes());
        let new_sha2 = crate::sha(&stage2.join("new.AppImage")).unwrap();
        let lock2 = crate::update_lock(&target).unwrap();
        let log2 = File::create(stage2.join("apply.log")).unwrap();
        let mut cmd2 = crate::helper_command(&fast_apply);
        cmd2.env("DISPLAY", "okilum-test-display")
            .env_remove("WAYLAND_DISPLAY")
            .env("PATH", &path_env)
            .arg("2147483647")
            .arg(&target)
            .arg(&stage2)
            .arg(&new_sha2)
            .arg(&old_sha)
            .stdout(Stdio::from(log2.try_clone().unwrap()))
            .stderr(Stdio::from(log2));
        let (mut helper2, _) = crate::start_helper(cmd2, lock2.as_raw_fd(), false).unwrap();
        drop(lock2);
        let status2 = helper2.wait().unwrap();
        assert!(status2.success(), "APPLY direct timeout restore succeeds");
        let pid2: u32 = fs::read_to_string(&probe_pid2_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _guard2 = PidCleanup(pid2, 0);
        assert!(wait_for_exit(pid2, 0, Duration::from_secs(5)));
        assert_eq!(fs::read(&target).unwrap(), v1_script.as_bytes());
        wait_for_file(&v1_marker, Duration::from_secs(5));
        assert!(fs::read_to_string(&v1_marker)
            .unwrap()
            .starts_with(&format!("{}|", stage2.display())));
    }

    #[test]
    fn pid_reuse_with_mismatched_starttime_does_not_kill_unrelated_process() {
        if crate::tests::run_in_child(
            "recovery::tests::pid_reuse_with_mismatched_starttime_does_not_kill_unrelated_process",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum.AppImage");
        let marker = dir.path().join("v1-ran");
        let v1 = format!("#!/bin/sh\nprintf ok > '{}'\n", marker.display());
        executable(&target, v1.as_bytes());
        let launcher = launcher_path(&target);
        write_launcher(&launcher, &target).unwrap();
        let stage = crate::stage_directory(&target).unwrap().keep();
        executable(&stage.join("previous.AppImage"), v1.as_bytes());
        executable(&target, b"#!/bin/sh\nexit 42\n");
        let new_sha = crate::sha(&target).unwrap();
        let old_sha = crate::sha(&stage.join("previous.AppImage")).unwrap();

        let mut unrelated = ChildGuard::new(Command::new("sleep").arg("30").spawn().unwrap());
        let actual_start = proc_stat_info_in(Path::new("/proc"), unrelated.id())
            .unwrap()
            .2;
        let bogus_start = actual_start.wrapping_add(12345).max(1);
        let state = write_test_state(
            &target,
            &stage,
            &new_sha,
            &old_sha,
            "probing",
            unrelated.id(),
            bogus_start,
        );

        let output = Command::new(&launcher).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            unrelated.try_wait().unwrap().is_none(),
            "unrelated process with reused PID must stay untouched"
        );
        assert!(!state.exists());
        assert_eq!(fs::read(&target).unwrap(), v1.as_bytes());
        assert_eq!(fs::read_to_string(&marker).unwrap(), "ok");
    }

    #[test]
    fn confirmed_update_never_rolls_back_and_late_confirm_clears_state() {
        if crate::tests::run_in_child(
            "recovery::tests::confirmed_update_never_rolls_back_and_late_confirm_clears_state",
        ) {
            return;
        }
        const NAME: &str =
            "recovery::tests::confirmed_update_never_rolls_back_and_late_confirm_clears_state";
        if std::env::var_os("OKILUM_TEST_LATE_CONFIRM").is_some() {
            assert!(crate::confirm_startup("5011", &"a".repeat(40), |_| ()).unwrap());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum.AppImage");
        let marker = dir.path().join("ran");
        let v2 = format!(
            "#!/bin/sh\nprintf 'v2:%s' \"$*\" > '{}'\n",
            marker.display()
        );
        executable(&target, v2.as_bytes());
        let launcher = launcher_path(&target);
        write_launcher(&launcher, &target).unwrap();
        let stage = crate::stage_directory(&target).unwrap().keep();
        executable(&stage.join("previous.AppImage"), b"#!/bin/sh\nprintf v1\n");
        let mut expected = test_release(&crate::sha(&target).unwrap());
        expected.build = 5011;
        fs::write(
            stage.join("expected.json"),
            serde_json::to_vec(&expected).unwrap(),
        )
        .unwrap();
        let old_sha = crate::sha(&stage.join("previous.AppImage")).unwrap();
        let state = write_test_state(
            &target,
            &stage,
            &expected.sha256,
            &old_sha,
            "timed_out",
            0,
            0,
        );

        // Late GUI confirmation after helper exited / timed out: confirm_startup
        // writes `started`, commits `completed`, and clears `.apply-state` when lock is free.
        let confirm = Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--nocapture"])
            .env("OKILUM_TEST_LATE_CONFIRM", "1")
            .env("APPIMAGE", &target)
            .env("OKILUM_APPIMAGE_UPDATE_RECEIPT", &stage)
            .output()
            .unwrap();
        assert!(
            confirm.status.success(),
            "late confirm failed: {}",
            String::from_utf8_lossy(&confirm.stderr)
        );
        assert!(stage.join("started").is_file());
        assert!(stage.join("completed").is_file());
        assert!(!state.exists(), "late confirm clears durable apply state");

        // Second scenario: `started` was written but helper crashed before committing
        // `completed` / clearing `.apply-state`; even with RESTORE_FLAG, launcher
        // commits `completed`, strips RESTORE_FLAG, and runs the confirmed update.
        let stage2 = crate::stage_directory(&target).unwrap().keep();
        executable(&stage2.join("previous.AppImage"), b"#!/bin/sh\nprintf v1\n");
        fs::write(
            stage2.join("expected.json"),
            serde_json::to_vec(&expected).unwrap(),
        )
        .unwrap();
        fs::write(stage2.join("started"), b"startup confirmed\n").unwrap();
        let state2 = write_test_state(
            &target,
            &stage2,
            &expected.sha256,
            &old_sha,
            "timed_out",
            0,
            0,
        );
        let output = Command::new(&launcher)
            .args([RESTORE_FLAG, "--vault", "keep"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stage2.join("completed").is_file());
        assert!(!state2.exists());
        assert_eq!(fs::read(&target).unwrap(), v2.as_bytes());
        assert_eq!(fs::read_to_string(&marker).unwrap(), "v2:--vault keep");
    }

    #[test]
    fn foreign_owned_appimage_can_enter_managed_startup_without_apply_state() {
        if crate::tests::run_in_child(
            "recovery::tests::foreign_owned_appimage_can_enter_managed_startup_without_apply_state",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut source = fs::canonicalize("/bin/true").unwrap();
        let euid = unsafe { libc::geteuid() };
        if euid == 0 {
            source = dir.path().join("root-test.AppImage");
            executable(&source, b"#!/bin/sh\nexit 0\n");
            std::os::unix::fs::chown(&source, Some(65534), None).unwrap();
        }
        assert_ne!(fs::metadata(&source).unwrap().uid(), euid);
        let home = dir.path().join("home");
        // Prevent this fixture from installing or executing the system binary.
        fs::write(&home, "").unwrap();
        assert!(matches!(
            enter_managed(&home, &source, 1, None),
            EnterManaged::Continue(_)
        ));
    }

    #[test]
    fn unverifiable_recovery_preserves_images_and_allows_launch() {
        if crate::tests::run_in_child(
            "recovery::tests::unverifiable_recovery_preserves_images_and_allows_launch",
        ) {
            return;
        }
        for shell in [true, false] {
            for case in [
                "external replacement",
                "copied backup",
                "missing stage",
                "missing backup",
            ] {
                let home = tempfile::tempdir().unwrap();
                let (target, _) = crate::installation::paths(home.path()).unwrap();
                executable(&target, b"#!/bin/sh\nprintf 'replacement started'");
                crate::installation::install(home.path(), &target, 2).unwrap();
                let stage = crate::stage_directory(&target).unwrap().keep();
                let backup = stage.join("previous.AppImage");
                fs::copy(&target, &backup).unwrap();
                executable(&backup, b"#!/bin/sh\nprintf 'previous started'");
                executable(&target, b"#!/bin/sh\nprintf 'replacement started'");
                let old_sha = crate::sha(&backup).unwrap();
                let new_sha = crate::sha(&target).unwrap();
                let state = write_test_state(&target, &stage, &new_sha, &old_sha, "probing", 0, 0);
                match case {
                    "external replacement" => {
                        executable(&target, b"#!/bin/sh\nprintf 'external started'")
                    }
                    "copied backup" => {
                        fs::copy(&backup, &target).unwrap();
                    }
                    "missing stage" => fs::remove_dir_all(&stage).unwrap(),
                    "missing backup" => fs::remove_file(&backup).unwrap(),
                    _ => unreachable!(),
                }
                let installed_before = fs::read(&target).unwrap();
                let backup_before = fs::read(&backup).ok();
                if shell {
                    let output = Command::new(launcher_path(&target))
                        .env_remove("DISPLAY")
                        .env_remove("WAYLAND_DISPLAY")
                        .output()
                        .unwrap();
                    assert!(
                        output.status.success() && !output.stdout.is_empty(),
                        "{case}: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    assert!(String::from_utf8_lossy(&output.stderr).contains("could not verify"));
                } else {
                    assert!(
                        matches!(
                            enter_managed(home.path(), &target, 2, None),
                            EnterManaged::Continue(_)
                        ),
                        "{case}"
                    );
                }
                assert!(!state.exists(), "{case}");
                assert_eq!(fs::read(&target).unwrap(), installed_before, "{case}");
                assert_eq!(fs::read(&backup).ok(), backup_before, "{case}");
            }
        }
    }

    #[test]
    fn fresh_download_hands_off_to_installed_image_when_recovery_is_unverifiable() {
        const TEST: &str =
            "recovery::tests::fresh_download_hands_off_to_installed_image_when_recovery_is_unverifiable";
        // Isolate installation too. The handoff below replaces only the inner child.
        if crate::tests::run_in_child(TEST) {
            return;
        }
        if let Some(home) = std::env::var_os("OKILUM_TEST_RECOVERY_HOME") {
            let home = Path::new(&home);
            let outcome = enter_managed(home, &home.join("Download.AppImage"), 3, None);
            panic!(
                "expected the installed AppImage to be executed, got continue={}",
                matches!(outcome, EnterManaged::Continue(_))
            );
        }
        let home = tempfile::tempdir().unwrap();
        let (target, _) = crate::installation::paths(home.path()).unwrap();
        executable(&target, b"#!/bin/sh\nprintf 'installed bytes started'");
        executable(
            &home.path().join("Download.AppImage"),
            b"#!/bin/sh\nexit 42\n",
        );
        crate::installation::install(home.path(), &target, 2).unwrap();
        let stage = crate::stage_directory(&target).unwrap().keep();
        let state = write_test_state(
            &target,
            &stage,
            &"f".repeat(64),
            &"a".repeat(64),
            "probing",
            0,
            0,
        );
        fs::remove_dir_all(&stage).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([TEST, "--exact", "--nocapture"])
            .env("OKILUM_TEST_RECOVERY_HOME", home.path())
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("installed bytes started"));
        assert!(!state.exists());
        assert_eq!(
            fs::read(&target).unwrap(),
            b"#!/bin/sh\nprintf 'installed bytes started'"
        );
    }

    #[test]
    fn active_helper_does_not_stall_pre_rename_startup_or_offer_restore() {
        if crate::tests::run_in_child(
            "recovery::tests::active_helper_does_not_stall_pre_rename_startup_or_offer_restore",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum.AppImage");
        executable(&target, b"#!/bin/sh\nprintf 'original started'");
        write_launcher(&launcher_path(&target), &target).unwrap();
        let stage = crate::stage_directory(&target).unwrap().keep();
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        let lock = crate::update_lock(&target).unwrap();
        let start = Instant::now();
        assert_eq!(
            recover_startup(&target).unwrap(),
            RecoveryOutcome::HelperActive
        );
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(stage.join("previous.AppImage").is_file());

        let old_sha = crate::sha(&target).unwrap();
        let replacement = stage.join("new.AppImage");
        executable(&replacement, b"#!/bin/sh\nexit 42\n");
        let new_sha = crate::sha(&replacement).unwrap();
        fs::rename(replacement, &target).unwrap();
        let mut probe = ChildGuard(Some(Command::new("sleep").arg("30").spawn().unwrap()));
        let pid = probe.0.as_ref().unwrap().id();
        let (_, _, start) = proc_stat_info_in(Path::new("/proc"), pid).unwrap();
        let state = write_test_state(&target, &stage, &new_sha, &old_sha, "probing", pid, start);
        assert_eq!(
            recover_startup(&target).unwrap(),
            RecoveryOutcome::HelperStarting
        );
        let output = Command::new(launcher_path(&target))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains("still starting"), "{message}");
        assert!(!message.contains(RESTORE_FLAG), "{message}");
        assert!(probe.try_wait().unwrap().is_none());
        assert!(state.exists());
        drop(lock);
    }

    #[test]
    fn missing_recovery_stage_does_not_block_uninstall() {
        let home = tempfile::tempdir().unwrap();
        let (target, _) = crate::installation::paths(home.path()).unwrap();
        executable(&target, b"#!/bin/sh\nexit 0\n");
        crate::installation::install(home.path(), &target, 2).unwrap();
        let stage = crate::stage_directory(&target).unwrap().keep();
        write_test_state(
            &target,
            &stage,
            &"f".repeat(64),
            &"a".repeat(64),
            "probing",
            0,
            0,
        );
        fs::remove_dir_all(&stage).unwrap();
        crate::installation::remove(home.path()).unwrap();
        assert!(!target.exists());
    }

    #[test]
    fn recovery_refuses_symlinks_and_unsafe_state() {
        if crate::tests::run_in_child("recovery::tests::recovery_refuses_symlinks_and_unsafe_state")
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum.AppImage");
        let outside = dir.path().join("outside-foreign");
        executable(&outside, b"foreign-keep");
        let launcher = launcher_path(&target);
        write_launcher(&launcher, &target).unwrap();

        // 1. Symlinked apply-state must refuse without clobbering outside file.
        executable(&target, b"#!/bin/sh\nexit 1\n");
        let state = apply_state_path(&target).unwrap();
        symlink(&outside, &state).unwrap();
        assert!(!Command::new(&launcher).status().unwrap().success());
        assert!(recover_startup(&target).is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"foreign-keep");
        fs::remove_file(&state).unwrap();

        // 2. Wrong-mode apply-state (0644) refuses.
        let stage = crate::stage_directory(&target).unwrap().keep();
        executable(&stage.join("previous.AppImage"), b"v1");
        let new_sha = crate::sha(&target).unwrap();
        let old_sha = crate::sha(&stage.join("previous.AppImage")).unwrap();
        write_test_state(&target, &stage, &new_sha, &old_sha, "probing", 0, 0);
        fs::set_permissions(&state, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!Command::new(&launcher).status().unwrap().success());
        assert_eq!(fs::read(&target).unwrap(), b"#!/bin/sh\nexit 1\n");

        // A symlinked target cannot redirect recovery to another file.
        fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(&target).unwrap();
        symlink(&outside, &target).unwrap();
        assert!(!Command::new(&launcher).status().unwrap().success());
        assert_eq!(fs::read(&outside).unwrap(), b"foreign-keep");
        fs::remove_file(&target).unwrap();
        fs::remove_file(&state).unwrap();

        // 5. prune_stages retains stage referenced by owned apply-state.
        let active_stage = crate::stage_directory(&target).unwrap().keep();
        executable(&target, b"v2");
        write_test_state(
            &target,
            &active_stage,
            &crate::sha(&target).unwrap(),
            &old_sha,
            "applying",
            0,
            0,
        );
        crate::prune_stages(&target).unwrap();
        assert!(active_stage.is_dir());
    }

    #[test]
    fn pre_rename_interrupted_apply_cleans_link_and_launches_original() {
        if crate::tests::run_in_child(
            "recovery::tests::pre_rename_interrupted_apply_cleans_link_and_launches_original",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum.AppImage");
        let marker = dir.path().join("v1-ok");
        let v1 = format!("#!/bin/sh\nprintf original > '{}'\n", marker.display());
        executable(&target, v1.as_bytes());
        let launcher = launcher_path(&target);
        write_launcher(&launcher, &target).unwrap();
        let stage = crate::stage_directory(&target).unwrap().keep();
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        let old_sha = crate::sha(&target).unwrap();
        let state = write_test_state(&target, &stage, &"f".repeat(64), &old_sha, "applying", 0, 0);

        let output = Command::new(&launcher).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!state.exists());
        assert!(!stage.join("previous.AppImage").exists());
        assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
        assert_eq!(fs::read_to_string(&marker).unwrap(), "original");
    }

    #[test]
    fn managed_install_upgrades_old_symlink_and_gio_desktop_recovers_interrupted_update() {
        if crate::tests::run_in_child(concat!(
            "recovery::tests::",
            "managed_install_upgrades_old_symlink_and_gio_desktop_recovers_interrupted_update"
        )) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let (image, command) = crate::installation::paths(home.path()).unwrap();
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::create_dir_all(command.parent().unwrap()).unwrap();
        let receipt = home.path().join("desktop-recovered");
        let v1 = format!(
            "#!/bin/sh\nprintf '%s\\n' \"${{{ROLLED_BACK_ENV}:-}}\" > '{}'\n",
            receipt.display()
        );
        let download = home.path().join("download.AppImage");
        executable(&download, v1.as_bytes());
        // Pre-seed old pre-#3309 ~/.local/bin/okilum symlink pointing directly to Okilum.AppImage.
        symlink(&image, &command).unwrap();
        assert_eq!(
            crate::installation::install(home.path(), &download, 7600).unwrap(),
            image
        );
        let launcher = launcher_path(&image);
        assert_eq!(fs::read_link(&command).unwrap(), launcher);

        // Simulate post-rename interrupted apply and launch via real libgio desktop parser.
        let stage = crate::stage_directory(&image).unwrap().keep();
        fs::hard_link(&image, stage.join("previous.AppImage")).unwrap();
        crate::installation::write_build_record(&stage.join("previous-build-record"), 7600, &image)
            .unwrap();
        let replacement = stage.join("new.AppImage");
        executable(&replacement, b"#!/bin/sh\nexit 42\n");
        crate::installation::note_incoming(&image, &replacement, 7700).unwrap();
        fs::rename(&replacement, &image).unwrap();
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7700));
        let new_sha = crate::sha(&image).unwrap();
        let old_sha = crate::sha(&stage.join("previous.AppImage")).unwrap();
        write_test_state(
            &image,
            &stage,
            &new_sha,
            &old_sha,
            "probing",
            999_999_992,
            1,
        );

        let (desktop, _) = crate::desktop::paths(home.path()).unwrap();
        let gio_result = Command::new("python3")
            .args([
                "-c",
                r#"import ctypes, sys
gio = ctypes.CDLL('libgio-2.0.so.0')
gio.g_desktop_app_info_new_from_filename.argtypes = [ctypes.c_char_p]
gio.g_desktop_app_info_new_from_filename.restype = ctypes.c_void_p
gio.g_app_info_launch.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
gio.g_app_info_launch.restype = ctypes.c_int
app = gio.g_desktop_app_info_new_from_filename(sys.argv[1].encode())
assert app, 'GLib rejected desktop entry'
err = ctypes.c_void_p()
assert gio.g_app_info_launch(app, None, None, ctypes.byref(err)), 'GIO launch failed'
"#,
            ])
            .arg(&desktop)
            .output()
            .unwrap();
        assert!(
            gio_result.status.success(),
            "{}",
            String::from_utf8_lossy(&gio_result.stderr)
        );
        wait_for_file(&receipt, Duration::from_secs(5));
        assert_eq!(
            fs::read_to_string(&receipt).unwrap(),
            format!("{}\n", stage.display())
        );
        assert_eq!(fs::read(&image).unwrap(), v1.as_bytes());

        assert_eq!(crate::installation::recorded_build_for(&image), Some(7600));

        // Launching an older external download after an interrupted self-update
        // restores v1 and its build record without downgrading to the older download.
        let older = home.path().join("old-launcher.AppImage");
        executable(&older, b"#!/bin/sh\nprintf older\n");
        let stage2 = crate::stage_directory(&image).unwrap().keep();
        executable(&stage2.join("previous.AppImage"), v1.as_bytes());
        fs::write(stage2.join("previous-build"), b"7600").unwrap();
        executable(&image, b"#!/bin/sh\nexit 42\n");
        let new_sha2 = crate::sha(&image).unwrap();
        write_test_state(&image, &stage2, &new_sha2, &old_sha, "probing", 0, 0);
        assert_eq!(
            crate::installation::install(home.path(), &older, 7400).unwrap(),
            image
        );
        assert_eq!(fs::read(&image).unwrap(), v1.as_bytes());
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7600));

        // Uninstall removes okilum-launch and apply-state cleanly once no live probe runs.
        let live_child = ChildGuard::new(Command::new("sleep").arg("30").spawn().unwrap());
        let live_start = proc_stat_info_in(Path::new("/proc"), live_child.id())
            .unwrap()
            .2;
        let state_live = write_test_state(
            &image,
            &stage2,
            &new_sha2,
            &old_sha,
            "probing",
            live_child.id(),
            live_start,
        );
        assert!(crate::installation::PreparedUninstall::prepare(home.path()).is_err());
        drop(live_child);
        fs::remove_file(&state_live).unwrap();
        crate::desktop::remove(home.path()).unwrap();
        crate::installation::remove(home.path()).unwrap();
        assert!(!image.parent().unwrap().exists());
    }

    #[test]
    fn explicit_restore_of_completed_update_updates_metadata_while_older_download_stays_blocked() {
        if crate::tests::run_in_child(concat!("recovery::tests::", "explicit_restore_of_completed_update_updates_metadata_while_older_download_stays_blocked")) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let v1_receipt = home.path().join("v1-launched");
        let v1_bytes = format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"${{{ROLLED_BACK_ENV}:-}}\" \"$*\" > '{}'\n",
            v1_receipt.display()
        );
        let v2_bytes = b"#!/bin/sh\nprintf 'v2'\n";

        let download_v1 = home.path().join("Downloads/v1.AppImage");
        executable(&download_v1, v1_bytes.as_bytes());
        let image = crate::installation::install(home.path(), &download_v1, 7600).unwrap();
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7600));

        // Simulate a completed self-update from 7600 -> 7700 (no .apply-state).
        let stage = crate::stage_directory(&image).unwrap().keep();
        let previous = stage.join("previous.AppImage");
        fs::hard_link(&image, &previous).unwrap();
        crate::installation::write_build_record(&stage.join("previous-build-record"), 7600, &image)
            .unwrap();
        fs::write(stage.join("previous-build"), b"7600").unwrap();
        let staged_v2 = stage.join("new.AppImage");
        executable(&staged_v2, v2_bytes);
        let v2_sha = crate::sha(&staged_v2).unwrap();
        let v1_sha = crate::sha(&previous).unwrap();
        let mut expected = test_release(&v2_sha);
        expected.build = 7700;
        fs::write(
            stage.join("expected.json"),
            serde_json::to_vec(&expected).unwrap(),
        )
        .unwrap();
        crate::write_private_atomic(&stage.join("expected-sha256"), v2_sha.as_bytes()).unwrap();
        crate::write_private_atomic(&stage.join("previous-sha256"), v1_sha.as_bytes()).unwrap();
        crate::installation::note_incoming(&image, &staged_v2, 7700).unwrap();
        fs::rename(&staged_v2, &image).unwrap();
        crate::installation::record_running(home.path(), &image, 7700).unwrap();
        fs::write(stage.join("completed"), b"committed\n").unwrap();
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7700));
        assert!(!apply_state_path(&image).unwrap().exists());

        // Normal launch of an unrelated older downloaded AppImage must stay blocked.
        let older = home.path().join("Downloads/older-7400.AppImage");
        executable(&older, b"#!/bin/sh\nprintf 'older'\n");
        assert_eq!(
            crate::installation::install(home.path(), &older, 7400).unwrap(),
            image
        );
        assert_eq!(fs::read(&image).unwrap(), v2_bytes);
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7700));

        // Resolving previous.AppImage inside an owned stage targets the managed image,
        // while an unrelated older download stays unresolved to itself.
        assert_eq!(resolve_restore_target(previous.clone()), image);
        assert_eq!(resolve_restore_target(older.clone()), older);

        // Explicit restore respects the update lock.
        let active_lock = crate::update_lock(&image).unwrap();
        assert_eq!(
            restore_completed_previous(&image, Duration::from_millis(50)).unwrap(),
            RecoveryOutcome::HelperActive
        );
        assert_eq!(fs::read(&image).unwrap(), v2_bytes);
        drop(active_lock);

        // Explicit restore via restore_previous_update restores v1 under the update lock
        // and updates committed build metadata to 7600.
        assert_eq!(
            restore_previous_update(&image).unwrap(),
            RecoveryOutcome::RestoredPrevious {
                stage: stage.clone()
            }
        );
        // Rust manual restore of a confirmed build keeps `completed` so the
        // restored process shows the neutral notice and records no failure (#4568).
        let rust_cmd = handoff_command(&image, &[], Some(&stage), None);
        let rust_env_stage = command_env(&rust_cmd, ROLLED_BACK_ENV)
            .flatten()
            .expect("Rust manual restore must pass stage in ROLLED_BACK_ENV");
        assert_eq!(PathBuf::from(&rust_env_stage), stage);
        let rust_record = home.path().join("rust-manual-failed.json");
        let rust_ev = crate::FailedUpdateTracker::new()
            .record_rollback(Some(Path::new(&rust_env_stage)), Some(&rust_record));
        assert!(rust_ev.manual_restore && !rust_ev.identity_known && rust_ev.show_notice);
        assert_eq!(rust_ev.notice_message(), crate::MANUAL_RESTORED_MESSAGE);
        assert!(!rust_record.exists());
        assert_eq!(fs::read(&image).unwrap(), v1_bytes.as_bytes());
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7600));
        assert!(!previous.exists());

        // Second restore sees no remaining previous.AppImage.
        assert_eq!(
            restore_previous_update(&image).unwrap(),
            RecoveryOutcome::Ready
        );

        // After explicit restore, the unrelated older download (7400) is still blocked by 7600.
        assert_eq!(
            crate::installation::install(home.path(), &older, 7400).unwrap(),
            image
        );
        assert_eq!(fs::read(&image).unwrap(), v1_bytes.as_bytes());
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7600));

        // Also verify explicit restore through okilum-launch --restore-previous-update.
        let stage2 = crate::stage_directory(&image).unwrap().keep();
        fs::hard_link(&image, stage2.join("previous.AppImage")).unwrap();
        crate::installation::write_build_record(
            &stage2.join("previous-build-record"),
            7600,
            &image,
        )
        .unwrap();
        fs::write(stage2.join("previous-build"), b"7600").unwrap();
        let staged_v2_again = stage2.join("new.AppImage");
        executable(&staged_v2_again, v2_bytes);
        let v2_sha_again = crate::sha(&staged_v2_again).unwrap();
        let v1_sha_again = crate::sha(&stage2.join("previous.AppImage")).unwrap();
        crate::write_private_atomic(&stage2.join("expected-sha256"), v2_sha_again.as_bytes())
            .unwrap();
        crate::write_private_atomic(&stage2.join("previous-sha256"), v1_sha_again.as_bytes())
            .unwrap();
        crate::installation::note_incoming(&image, &staged_v2_again, 7700).unwrap();
        fs::rename(&staged_v2_again, &image).unwrap();
        crate::installation::record_running(home.path(), &image, 7700).unwrap();
        fs::write(stage2.join("completed"), b"committed\n").unwrap();

        // Hold .install-lock briefly to prove okilum-launch serializes on install-lock too.
        let install_lock = crate::installation::lock_install_if_managed(&image)
            .unwrap()
            .unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(install_lock);
        });
        let launcher = launcher_path(&image);
        let started = Instant::now();
        let output = Command::new(&launcher)
            .args([RESTORE_FLAG, "--vault", "keep"])
            .output()
            .unwrap();
        releaser.join().unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(200),
            "launcher must wait for .install-lock before restoring"
        );
        assert!(
            output.status.success(),
            "launcher explicit restore failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read(&image).unwrap(), v1_bytes.as_bytes());
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7600));
        assert_eq!(
            fs::read_to_string(&v1_receipt).unwrap(),
            format!("{}|--vault keep\n", stage2.display())
        );
        // Shell launcher manual restore of a confirmed build also keeps
        // `completed` so the restored process shows the neutral notice (#4568).
        let shell_record = home.path().join("shell-manual-failed.json");
        let shell_ev =
            crate::FailedUpdateTracker::new().record_rollback(Some(&stage2), Some(&shell_record));
        assert!(shell_ev.manual_restore && !shell_ev.identity_known && shell_ev.show_notice);
        assert_eq!(shell_ev.notice_message(), crate::MANUAL_RESTORED_MESSAGE);
        assert!(!shell_record.exists());
    }

    #[test]
    fn completed_restore_fails_closed_without_checksum_receipts_and_avoids_temp_symlinks() {
        if crate::tests::run_in_child(concat!(
            "recovery::tests::",
            "completed_restore_fails_closed_without_checksum_receipts_and_avoids_temp_symlinks"
        )) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let v1_bytes = b"#!/bin/sh\nprintf 'v1'\n";
        let v2_bytes = b"#!/bin/sh\nprintf 'v2'\n";
        let download_v1 = home.path().join("Downloads/v1.AppImage");
        executable(&download_v1, v1_bytes);
        let image = crate::installation::install(home.path(), &download_v1, 7600).unwrap();
        let launcher = launcher_path(&image);

        // Completed stage WITHOUT expected-sha256 / previous-sha256 must fail closed
        // in both Rust and the okilum-launch shell wrapper.
        let stage = crate::stage_directory(&image).unwrap().keep();
        fs::hard_link(&image, stage.join("previous.AppImage")).unwrap();
        crate::installation::write_build_record(&stage.join("previous-build-record"), 7600, &image)
            .unwrap();
        fs::write(stage.join("previous-build"), b"7600").unwrap();
        let staged_v2 = stage.join("new.AppImage");
        executable(&staged_v2, v2_bytes);
        crate::installation::note_incoming(&image, &staged_v2, 7700).unwrap();
        fs::rename(&staged_v2, &image).unwrap();
        crate::installation::record_running(home.path(), &image, 7700).unwrap();
        fs::write(stage.join("completed"), b"committed\n").unwrap();

        assert!(
            restore_previous_update(&image).is_err(),
            "Rust completed restore must fail closed when checksum receipts are missing"
        );
        assert_eq!(fs::read(&image).unwrap(), v2_bytes);
        assert!(stage.join("previous.AppImage").is_file());

        let out = Command::new(&launcher).arg(RESTORE_FLAG).output().unwrap();
        assert!(
            !out.status.success(),
            "launcher completed restore must fail closed when checksum receipts are missing"
        );
        assert_eq!(fs::read(&image).unwrap(), v2_bytes);
        assert!(stage.join("previous.AppImage").is_file());

        // Plant a symlink at .appimage-build.tmp pointing to a victim file; shell
        // restore with valid checksum receipts must never truncate the victim.
        let victim = home.path().join("victim.txt");
        fs::write(&victim, b"untouched").unwrap();
        symlink(&victim, image.with_file_name(".appimage-build.tmp")).unwrap();
        let v2_sha = crate::sha(&image).unwrap();
        let v1_sha = crate::sha(&stage.join("previous.AppImage")).unwrap();
        // Mismatched expected-sha256 (e.g. unrelated image installed) must also fail closed.
        let wrong_sha = "0".repeat(64);
        crate::write_private_atomic(&stage.join("expected-sha256"), wrong_sha.as_bytes()).unwrap();
        crate::write_private_atomic(&stage.join("previous-sha256"), v1_sha.as_bytes()).unwrap();
        assert!(restore_previous_update(&image).is_err());
        assert!(!Command::new(&launcher)
            .arg(RESTORE_FLAG)
            .output()
            .unwrap()
            .status
            .success());
        assert_eq!(fs::read(&image).unwrap(), v2_bytes);

        fs::remove_file(stage.join("expected-sha256")).unwrap();
        crate::write_private_atomic(&stage.join("expected-sha256"), v2_sha.as_bytes()).unwrap();

        let out = Command::new(&launcher).arg(RESTORE_FLAG).output().unwrap();
        assert!(
            out.status.success(),
            "launcher restore with valid receipts failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::read(&image).unwrap(), v1_bytes);
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7600));
        assert_eq!(
            fs::read(&victim).unwrap(),
            b"untouched",
            "shell build-record write must not follow a symlink at .appimage-build.tmp"
        );
    }

    #[test]
    fn completed_restore_r2_receipt_parity_identity_drift_lock_order_and_stderr() {
        if crate::tests::run_in_child(concat!(
            "recovery::tests::",
            "completed_restore_r2_receipt_parity_identity_drift_lock_order_and_stderr"
        )) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let v1_bytes = b"#!/bin/sh\nprintf 'restored-stderr\\n' >&2\nprintf 'v1'\n";
        let v2_bytes = b"#!/bin/sh\nprintf 'v2'\n";
        let download_v1 = home.path().join("Downloads/v1.AppImage");
        executable(&download_v1, v1_bytes);
        let image = crate::installation::install(home.path(), &download_v1, 7600).unwrap();
        let launcher = launcher_path(&image);

        // Set up a completed update stage.
        let stage = crate::stage_directory(&image).unwrap().keep();
        let previous = stage.join("previous.AppImage");
        fs::hard_link(&image, &previous).unwrap();
        crate::installation::write_build_record(&stage.join("previous-build-record"), 7600, &image)
            .unwrap();
        crate::write_private_atomic(&stage.join("previous-build"), b"7600").unwrap();
        let staged_v2 = stage.join("new.AppImage");
        executable(&staged_v2, v2_bytes);
        let v2_sha = crate::sha(&staged_v2).unwrap();
        let v1_sha = crate::sha(&previous).unwrap();
        crate::write_private_atomic(&stage.join("expected-sha256"), v2_sha.as_bytes()).unwrap();
        crate::write_private_atomic(&stage.join("previous-sha256"), v1_sha.as_bytes()).unwrap();
        crate::installation::note_incoming(&image, &staged_v2, 7700).unwrap();
        fs::rename(&staged_v2, &image).unwrap();
        crate::installation::promote_incoming_build(&image).unwrap();
        fs::write(stage.join("completed"), b"committed\n").unwrap();

        // 1a. Conflicting expected.json must fail closed in BOTH Rust and launcher,
        // and launcher error stderr must be preserved.
        let wrong_expected = test_release(&"f".repeat(64));
        fs::write(
            stage.join("expected.json"),
            serde_json::to_vec(&wrong_expected).unwrap(),
        )
        .unwrap();
        assert!(restore_previous_update(&image).is_err());
        let out = Command::new(&launcher).arg(RESTORE_FLAG).output().unwrap();
        assert!(
            !out.status.success(),
            "launcher must reject conflicting expected.json"
        );
        assert!(
            !out.stderr.is_empty(),
            "launcher error stderr must not be silenced"
        );
        assert_eq!(fs::read(&image).unwrap(), v2_bytes);

        // 1b. Symlinked expected.json must fail closed in BOTH Rust and launcher.
        fs::remove_file(stage.join("expected.json")).unwrap();
        let decoys = home.path().join("decoy-expected.json");
        fs::write(&decoys, serde_json::to_vec(&test_release(&v2_sha)).unwrap()).unwrap();
        symlink(&decoys, stage.join("expected.json")).unwrap();
        assert!(
            restore_previous_update(&image).is_err(),
            "Rust must reject symlinked expected.json"
        );
        let out = Command::new(&launcher).arg(RESTORE_FLAG).output().unwrap();
        assert!(
            !out.status.success(),
            "launcher must reject symlinked expected.json"
        );
        fs::remove_file(stage.join("expected.json")).unwrap();

        // 1c. Non-0600 digest file (including special mode bits like sticky 0o1600)
        // must fail closed in Rust (parity with launcher).
        for bad_mode in [0o700, 0o1600] {
            fs::set_permissions(
                stage.join("expected-sha256"),
                fs::Permissions::from_mode(bad_mode),
            )
            .unwrap();
            assert!(
                restore_previous_update(&image).is_err(),
                "Rust must require exact 0600 mode on digest receipts (mode={bad_mode:o})"
            );
        }
        fs::set_permissions(
            stage.join("expected-sha256"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();

        // 1d. Incomplete, malformed, duplicate-key, NaN, or u64-overflow expected.json
        // must fail closed identically in BOTH Rust and launcher.
        let valid_json = serde_json::to_string(&test_release(&v2_sha)).unwrap();
        let dup_sha_json = valid_json.replacen(
            &format!(r#""sha256":"{v2_sha}""#),
            &format!(r#""sha256":"{}","sha256":"{v2_sha}""#, "f".repeat(64)),
            1,
        );
        let nan_build_json = valid_json.replacen(r#""build":5011"#, r#""build":NaN"#, 1);
        let overflow_build_json =
            valid_json.replacen(r#""build":5011"#, r#""build":18446744073709551616"#, 1);
        for bad_json in [
            format!(r#"{{"sha256":"{v2_sha}"}}"#),
            format!(r#"{{"sha256":"{v2_sha}", broken"#),
            dup_sha_json,
            nan_build_json,
            overflow_build_json,
        ] {
            fs::write(stage.join("expected.json"), bad_json.as_bytes()).unwrap();
            assert!(
                restore_previous_update(&image).is_err(),
                "Rust must reject invalid expected.json: {bad_json}"
            );
            let out = Command::new(&launcher).arg(RESTORE_FLAG).output().unwrap();
            assert!(
                !out.status.success(),
                "launcher must reject invalid expected.json: {bad_json}"
            );
        }
        fs::remove_file(stage.join("expected.json")).unwrap();

        // 2 & 5. Backup with drifted inode (same bytes matching previous-sha256,
        // different inode from stale previous-build-record): launcher must still
        // restore with valid committed build 7600 AND preserve relaunched stderr.
        let drifted = stage.join("drifted.AppImage");
        executable(&drifted, v1_bytes);
        fs::rename(&drifted, &previous).unwrap();
        let out = Command::new(&launcher).arg(RESTORE_FLAG).output().unwrap();
        assert!(
            out.status.success(),
            "launcher restore with drifted backup inode failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::read(&image).unwrap(), v1_bytes);
        assert_eq!(
            crate::installation::recorded_build_for(&image),
            Some(7600),
            "drifted backup inode must still produce a valid committed build record"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("restored-stderr"),
            "relaunched executable stderr must be preserved; got: {:?}",
            String::from_utf8_lossy(&out.stderr)
        );

        // 4. Pending-state branch with --restore-previous-update must acquire
        // .install-lock before recovering .apply-state.
        let stage_p = crate::stage_directory(&image).unwrap().keep();
        fs::hard_link(&image, stage_p.join("previous.AppImage")).unwrap();
        crate::installation::write_build_record(
            &stage_p.join("previous-build-record"),
            7600,
            &image,
        )
        .unwrap();
        let staged_v2_p = stage_p.join("new.AppImage");
        executable(&staged_v2_p, v2_bytes);
        let new_sha_p = crate::sha(&staged_v2_p).unwrap();
        let old_sha_p = crate::sha(&stage_p.join("previous.AppImage")).unwrap();
        crate::installation::note_incoming(&image, &staged_v2_p, 7700).unwrap();
        fs::rename(&staged_v2_p, &image).unwrap();
        write_test_state(&image, &stage_p, &new_sha_p, &old_sha_p, "probing", 0, 0);

        let install_lock = crate::installation::lock_install_if_managed(&image)
            .unwrap()
            .unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(install_lock);
        });
        let started = Instant::now();
        let out = Command::new(&launcher).arg(RESTORE_FLAG).output().unwrap();
        releaser.join().unwrap();
        assert!(
            out.status.success(),
            "pending-state launcher restore failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            started.elapsed() >= Duration::from_millis(200),
            "pending-state --restore-previous-update must wait on .install-lock"
        );
        assert_eq!(fs::read(&image).unwrap(), v1_bytes);
        assert_eq!(crate::installation::recorded_build_for(&image), Some(7600));
    }

    #[test]
    fn enter_managed_refresh_caches_skips_unchanged_and_runs_async_on_change() {
        if crate::tests::run_in_child(concat!(
            "recovery::tests::",
            "enter_managed_refresh_caches_skips_unchanged_and_runs_async_on_change"
        )) {
            return;
        }
        const TEST: &str =
            "recovery::tests::enter_managed_refresh_caches_skips_unchanged_and_runs_async_on_change";
        if let Some(case) = std::env::var_os("OKILUM_TEST_CACHE_REFRESH_CASE") {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap());
            let (target, _) = crate::installation::paths(&home).unwrap();
            let outcome = enter_managed(&home, &target, 2, None);
            assert!(
                matches!(outcome, EnterManaged::Continue(None)),
                "unexpected outcome for {case:?}"
            );
            if case == "changed" {
                // The fake refresher writes only after the gate opens (or 30 s
                // later), so an entry here means enter_managed waited for it.
                let probe = PathBuf::from(std::env::var_os("OKILUM_FAKE_REFRESH_PROBE").unwrap());
                assert!(
                    !probe.exists(),
                    "enter_managed blocked synchronously on refresh_caches"
                );
                fs::write(std::env::var_os("OKILUM_FAKE_REFRESH_GATE").unwrap(), b"").unwrap();
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let text = fs::read_to_string(&probe).unwrap_or_default();
                    if text.contains("desktop\n") && text.contains("icon\n") {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "background refresh_caches did not finish in time; probe={text:?}"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
            } else {
                // Give an unwanted background refresh time to show itself.
                std::thread::sleep(Duration::from_millis(300));
            }
            return;
        }

        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let fake_bin = sandbox.path().join("bin");
        fs::create_dir_all(&fake_bin).unwrap();
        executable(
            &fake_bin.join("update-desktop-database"),
            b"#!/bin/sh\nn=0\nwhile [ -n \"${OKILUM_FAKE_REFRESH_GATE:-}\" ] && [ ! -e \"$OKILUM_FAKE_REFRESH_GATE\" ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\nprintf 'desktop\\n' >> \"$OKILUM_FAKE_REFRESH_PROBE\"\n",
        );
        executable(
            &fake_bin.join("gtk-update-icon-cache"),
            b"#!/bin/sh\nprintf 'icon\\n' >> \"$OKILUM_FAKE_REFRESH_PROBE\"\n",
        );
        let path_env = format!(
            "{}:{}",
            fake_bin.display(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
        );

        let (target, _) = crate::installation::paths(&home).unwrap();
        executable(&target, b"#!/bin/sh\nexit 0\n");
        crate::installation::install(&home, &target, 2).unwrap();

        // A desktop session has already indexed the entry. Without a fresh
        // cache "unchanged" means stale, and the background refresh races exit.
        let (desktop, _) = crate::desktop::paths(&home).unwrap();
        fs::write(desktop.with_file_name("mimeinfo.cache"), b"").unwrap();

        // 1. Unchanged desktop entry & icon: enter_managed must not run cache refreshers.
        let probe_unchanged = sandbox.path().join("probe-unchanged");
        let out = Command::new(std::env::current_exe().unwrap())
            .args([TEST, "--exact", "--nocapture"])
            .env("HOME", &home)
            .env("PATH", &path_env)
            .env("OKILUM_TEST_CACHE_REFRESH_CASE", "unchanged")
            .env("OKILUM_FAKE_REFRESH_PROBE", &probe_unchanged)
            .env_remove("XDG_DATA_HOME")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "unchanged child failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !probe_unchanged.exists(),
            "refresh_caches ran despite unchanged desktop entry and icon: {:?}",
            fs::read_to_string(&probe_unchanged).ok()
        );

        // 2. Changed desktop entry (simulating update): enter_managed must return
        // without blocking and refresh caches on a background thread.
        let mut content = fs::read_to_string(&desktop).unwrap();
        content.push_str("# stale entry before update\n");
        fs::write(&desktop, content).unwrap();

        let probe_changed = sandbox.path().join("probe-changed");
        let out = Command::new(std::env::current_exe().unwrap())
            .args([TEST, "--exact", "--nocapture"])
            .env("HOME", &home)
            .env("PATH", &path_env)
            .env("OKILUM_TEST_CACHE_REFRESH_CASE", "changed")
            .env(
                "OKILUM_FAKE_REFRESH_GATE",
                sandbox.path().join("refresh-gate"),
            )
            .env("OKILUM_FAKE_REFRESH_PROBE", &probe_changed)
            .env_remove("XDG_DATA_HOME")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "changed child failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Unpacked runtime fixture for `image` that records the environment the
    /// launcher handed it (#3910 F1).
    fn unpacked_env_probe(image: &Path, build: u64, receipt: &Path) -> PathBuf {
        let tree = crate::unpacked::version_dir(image, build).unwrap();
        let script = format!(
            "#!/bin/sh\nprintf 'APPIMAGE=%s\\nAPPDIR=%s\\nEXTRACT=%s\\nRECEIPT=%s\\nROLLED=%s\\nARGS=%s\\n' \
             \"${{APPIMAGE-<unset>}}\" \"${{APPDIR-<unset>}}\" \"${{APPIMAGE_EXTRACT_AND_RUN-<unset>}}\" \
             \"${{OKILUM_APPIMAGE_UPDATE_RECEIPT-<unset>}}\" \"${{{ROLLED_BACK_ENV}-<unset>}}\" \"$*\" > '{}'\n",
            receipt.display()
        );
        executable(&crate::unpacked::runtime_binary(&tree), script.as_bytes());
        crate::unpacked::write_active_record(image, build).unwrap();
        tree
    }

    fn unpacked_env_expected(
        image: &Path,
        tree: &Path,
        receipt: Option<&Path>,
        rolled: Option<&Path>,
        args: &str,
    ) -> String {
        let show = |path: Option<&Path>| path.map_or("<unset>".into(), |p| p.display().to_string());
        format!(
            "APPIMAGE={}\nAPPDIR={}\nEXTRACT=<unset>\nRECEIPT={}\nROLLED={}\nARGS={args}\n",
            image.display(),
            tree.display(),
            show(receipt),
            show(rolled),
        )
    }

    #[test]
    fn unpacked_launchers_export_managed_appimage_path() {
        if crate::tests::run_in_child(
            "recovery::tests::unpacked_launchers_export_managed_appimage_path",
        ) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let receipt = home.path().join("unpacked-env.txt");
        let download = home.path().join("download.AppImage");
        executable(&download, b"#!/bin/sh\nexit 42\n");
        let image = crate::installation::install(home.path(), &download, 7547).unwrap();
        let tree = unpacked_env_probe(&image, 7547, &receipt);
        let (_, command) = crate::installation::paths(home.path()).unwrap();
        let desktop = crate::desktop::launcher(home.path()).unwrap();
        assert!(desktop.is_file(), "desktop launcher installed");
        for launcher in [&command, &desktop] {
            fs::remove_file(&receipt).ok();
            // A stale APPIMAGE/extract flag in the caller's environment must
            // not leak: the unpacked build sees the managed image only.
            let output = Command::new(launcher)
                .env("APPIMAGE", "/stale/Other.AppImage")
                .env("APPIMAGE_EXTRACT_AND_RUN", "1")
                .env_remove("OKILUM_APPIMAGE_UPDATE_RECEIPT")
                .env_remove(ROLLED_BACK_ENV)
                .arg("--build-info")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{} failed: {}",
                launcher.display(),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                fs::read_to_string(&receipt).unwrap(),
                unpacked_env_expected(&image, &tree, None, None, "--build-info"),
                "launcher {}",
                launcher.display()
            );
        }

        // The APPLY probe child runs `OKILUM_APPIMAGE_UPDATE_RECEIPT=$stage
        // runtime_exec`: confirm_startup resolves the target from APPIMAGE,
        // so the unpacked build must receive both.
        let stage = crate::stage_directory(&image).unwrap().keep();
        fs::remove_file(&receipt).ok();
        let output = Command::new(&command)
            .env_remove("APPIMAGE")
            .env("OKILUM_APPIMAGE_UPDATE_RECEIPT", &stage)
            .env_remove(ROLLED_BACK_ENV)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            fs::read_to_string(&receipt).unwrap(),
            unpacked_env_expected(&image, &tree, Some(&stage), None, "")
        );
    }

    #[test]
    fn launcher_rollback_to_unpacked_previous_exports_managed_appimage_path() {
        if crate::tests::run_in_child(
            "recovery::tests::launcher_rollback_to_unpacked_previous_exports_managed_appimage_path",
        ) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let receipt = home.path().join("unpacked-env.txt");
        let v1_script = b"#!/bin/sh\nexit 41\n";
        let download = home.path().join("download.AppImage");
        executable(&download, v1_script);
        let image = crate::installation::install(home.path(), &download, 7547).unwrap();
        let tree = unpacked_env_probe(&image, 7547, &receipt);
        let (_, command) = crate::installation::paths(home.path()).unwrap();

        // Helper killed after the rename: broken v2 on target, v1 and its
        // unpacked build recorded in the stage, durable state with a dead PID.
        let stage = crate::stage_directory(&image).unwrap().keep();
        executable(&stage.join("previous.AppImage"), v1_script);
        crate::unpacked::record_previous_unpacked_build(&stage, 7547).unwrap();
        crate::unpacked::write_active_record(&image, 7548).unwrap();
        executable(&image, b"#!/bin/sh\nexit 42\n");
        let new_sha = crate::sha(&image).unwrap();
        let old_sha = crate::sha(&stage.join("previous.AppImage")).unwrap();
        fs::write(
            stage.join("expected.json"),
            serde_json::to_vec(&test_release(&new_sha)).unwrap(),
        )
        .unwrap();
        let state = write_test_state(
            &image,
            &stage,
            &new_sha,
            &old_sha,
            "probing",
            999_999_991,
            12345,
        );

        let output = Command::new(&command)
            .env_remove("APPIMAGE")
            .env_remove("OKILUM_APPIMAGE_UPDATE_RECEIPT")
            .env_remove(ROLLED_BACK_ENV)
            .args(["--vault", "v"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "launcher recovery failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!state.exists(), "apply-state cleared after recovery");
        assert_eq!(fs::read(&image).unwrap(), v1_script);
        assert_eq!(
            crate::unpacked::read_active_build(&image).unwrap(),
            Some(7547)
        );
        assert_eq!(
            fs::read_to_string(&receipt).unwrap(),
            unpacked_env_expected(&image, &tree, None, Some(&stage), "--vault v")
        );
    }

    /// `Some(None)` = removed, `Some(Some(v))` = set, `None` = inherited.
    fn command_env(command: &Command, key: &str) -> Option<Option<OsString>> {
        command
            .get_envs()
            .find(|(name, _)| *name == std::ffi::OsStr::new(key))
            .map(|(_, value)| value.map(OsString::from))
    }

    #[test]
    fn rust_relaunch_of_unpacked_build_exports_managed_appimage_path() {
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join(".local/share/okilum/Okilum.AppImage");
        executable(&image, b"#!/bin/sh\nexit 42\n");
        let tree = unpacked_env_probe(&image, 9, &home.path().join("unused"));
        let stage = home.path().join("stage");
        let command = image_command(&image, &["--x".into()], Some(&stage));
        assert_eq!(
            command.get_program(),
            crate::unpacked::runtime_binary(&tree).as_os_str()
        );
        let set = |path: &Path| Some(Some(path.as_os_str().to_owned()));
        assert_eq!(command_env(&command, "APPIMAGE"), set(&image));
        assert_eq!(command_env(&command, "APPDIR"), set(&tree));
        assert_eq!(command_env(&command, ROLLED_BACK_ENV), set(&stage));
        assert_eq!(
            command_env(&command, "APPIMAGE_EXTRACT_AND_RUN"),
            Some(None)
        );
        assert_eq!(
            command_env(&command, "OKILUM_APPIMAGE_UPDATE_RECEIPT"),
            Some(None)
        );

        // Without an active unpacked build the AppImage runtime sets APPIMAGE itself.
        crate::unpacked::remove_active(&image).unwrap();
        let command = image_command(&image, &[], None);
        assert_eq!(command.get_program(), image.as_os_str());
        assert_eq!(command_env(&command, "APPIMAGE"), Some(None));
        assert_eq!(
            command_env(&command, "APPIMAGE_EXTRACT_AND_RUN"),
            Some(Some("1".into()))
        );
    }

    #[test]
    fn managed_launch_from_unpacked_build_continues_without_reexec() {
        if crate::tests::run_in_child(
            "recovery::tests::managed_launch_from_unpacked_build_continues_without_reexec",
        ) {
            return;
        }
        // What the unpacked build now sees: APPIMAGE = the managed image, with
        // an active unpacked tree for this build. enter_managed must continue
        // in-process (an exec here would replace the test runner).
        let home = tempfile::tempdir().unwrap();
        let download = home.path().join("download.AppImage");
        executable(&download, b"#!/bin/sh\nexit 42\n");
        let image = crate::installation::install(home.path(), &download, 7547).unwrap();
        let receipt = home.path().join("unpacked-env.txt");
        unpacked_env_probe(&image, 7547, &receipt);
        for _ in 0..2 {
            let outcome = enter_managed(home.path(), &image, 7547, None);
            assert!(
                matches!(outcome, EnterManaged::Continue(None)),
                "unexpected outcome"
            );
        }
        assert!(!receipt.exists(), "no relaunch of the unpacked build");
        assert_eq!(
            crate::unpacked::read_active_build(&image).unwrap(),
            Some(7547)
        );
    }
}

#[cfg(test)]
mod f5_launcher_refresh_tests {
    //! #3910 F5: installs made by 8599–8607 keep an `okilum-launch` that
    //! unsets `APPIMAGE`. Receipt starts and unpacked starts must refresh it.
    use super::*;

    fn executable(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Runtime fixture that records the `APPIMAGE` it was started with.
    fn appimage_probe(image: &Path, build: u64, receipt: &Path) -> PathBuf {
        let tree = crate::unpacked::version_dir(image, build).unwrap();
        let script = format!(
            "#!/bin/sh\nprintf 'APPIMAGE=%s\\n' \"${{APPIMAGE-<unset>}}\" >> '{}'\n",
            receipt.display()
        );
        executable(&crate::unpacked::runtime_binary(&tree), script.as_bytes());
        crate::unpacked::write_active_record(image, build).unwrap();
        tree
    }

    /// The launcher as 8599–8607 wrote it: same header and flow, but the
    /// unpacked runtime is started with `APPIMAGE` unset.
    fn seed_pre_f1_launcher(image: &Path) -> PathBuf {
        let launcher = launcher_path(image);
        let fresh = launcher_script(image).unwrap();
        let old = fresh.replace("export APPIMAGE=\"$target\"", ":");
        assert_ne!(old, fresh, "fixture must remove the F1 export");
        fs::write(&launcher, &old).unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        validate_owned_launcher(&launcher).unwrap();
        launcher
    }

    /// Start the `okilum` command the way a menu/terminal launch does and
    /// return the `APPIMAGE` the unpacked runtime saw.
    fn launch_appimage_seen(command: &Path, receipt: &Path) -> String {
        fs::remove_file(receipt).ok();
        let mut start = Command::new(command);
        start
            .env_remove("APPIMAGE")
            .env_remove("APPIMAGE_EXTRACT_AND_RUN")
            .env_remove("OKILUM_APPIMAGE_UPDATE_RECEIPT")
            .env_remove(ROLLED_BACK_ENV);
        let output = crate::tests::retry_text_busy(|| start.output()).unwrap();
        assert!(
            output.status.success(),
            "launch failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        fs::read_to_string(receipt).unwrap()
    }

    fn assert_current_launcher(launcher: &Path, image: &Path) {
        let text = fs::read_to_string(launcher).unwrap();
        assert_eq!(text, launcher_script(image).unwrap());
        assert!(text.contains("export APPIMAGE=\"$target\""));
        let meta = fs::symlink_metadata(launcher).unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.mode() & 0o777, 0o755);
    }

    #[test]
    fn receipt_confirmation_refreshes_pre_f1_unpacked_launcher() {
        if crate::tests::run_in_child(
            "recovery::f5_launcher_refresh_tests::receipt_confirmation_refreshes_pre_f1_unpacked_launcher",
        ) {
            return;
        }
        const MODE: &str = "OKILUM_F5_RECEIPT_CONFIRM_TEST";
        const NAME: &str =
            "recovery::f5_launcher_refresh_tests::receipt_confirmation_refreshes_pre_f1_unpacked_launcher";
        if std::env::var_os(MODE).is_some() {
            match crate::confirm_startup("5011", &"a".repeat(40), |_| ()) {
                Ok(true) => return,
                Ok(false) => std::process::exit(3),
                Err(error) => {
                    eprintln!("confirm_startup: {error:#}");
                    std::process::exit(2)
                }
            }
        }
        let home = tempfile::tempdir().unwrap();
        let receipt = home.path().join("appimage-seen.txt");
        let download = home.path().join("download.AppImage");
        executable(&download, b"#!/bin/sh\nexit 42\n");
        let image = crate::installation::install(home.path(), &download, 5011).unwrap();
        appimage_probe(&image, 5011, &receipt);
        let (_, command) = crate::installation::paths(home.path()).unwrap();
        let launcher = seed_pre_f1_launcher(&image);
        // Control: the seeded launcher really hides APPIMAGE.
        assert_eq!(
            launch_appimage_seen(&command, &receipt),
            "APPIMAGE=<unset>\n"
        );

        // Receipt start of the delivered build (beta-deliver / APPLY probe).
        let stage = crate::stage_directory(&image).unwrap().keep();
        let release = serde_json::json!({
            "schema": 1, "platform": "linux-appimage", "channel": "beta",
            "build": 5011, "version": "0.1.5011", "source": "a".repeat(40),
            "filename": crate::IMAGE, "sha256": crate::sha(&image).unwrap(),
            "size": 100, "key": format!("okilum/linux/builds/5011/{}", crate::IMAGE),
            "fingerprint": crate::FINGERPRINT, "provenance_sha256": "c".repeat(64),
        });
        fs::write(
            stage.join("expected.json"),
            serde_json::to_vec(&release).unwrap(),
        )
        .unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(MODE, "confirm")
            .env("APPIMAGE", &image)
            .env("OKILUM_APPIMAGE_UPDATE_RECEIPT", &stage)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "confirm failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stage.join("started").is_file(), "receipt confirmed");

        assert_current_launcher(&launcher, &image);
        assert_eq!(
            launch_appimage_seen(&command, &receipt),
            format!("APPIMAGE={}\n", image.display())
        );
    }

    #[test]
    fn unpacked_startup_refreshes_pre_f1_launcher_once() {
        let home = tempfile::tempdir().unwrap();
        let receipt = home.path().join("appimage-seen.txt");
        let download = home.path().join("download.AppImage");
        executable(&download, b"#!/bin/sh\nexit 42\n");
        let image = crate::installation::install(home.path(), &download, 7547).unwrap();
        let tree = appimage_probe(&image, 7547, &receipt);
        let exe = crate::unpacked::runtime_binary(&tree);
        let (_, command) = crate::installation::paths(home.path()).unwrap();
        let launcher = seed_pre_f1_launcher(&image);
        let stale = fs::read(&launcher).unwrap();
        assert_eq!(
            launch_appimage_seen(&command, &receipt),
            "APPIMAGE=<unset>\n"
        );

        // Only the runtime of that tree may refresh it.
        use crate::installation::refresh_launcher_for_unpacked_runtime as refresh;
        let not_build = image.parent().unwrap().join("unpacked/next");
        let rejected = [
            (tree.clone(), home.path().join("bin/okilum")),
            (
                not_build.clone(),
                crate::unpacked::runtime_binary(&not_build),
            ),
            (
                PathBuf::from("unpacked/7547"),
                PathBuf::from("unpacked/7547/usr/bin/okilum"),
            ),
        ];
        for (appdir, exe) in &rejected {
            assert!(!refresh(appdir, exe).unwrap(), "{}", appdir.display());
        }
        assert_eq!(fs::read(&launcher).unwrap(), stale);

        assert!(refresh(&tree, &exe).unwrap(), "stale launcher rewritten");
        assert_current_launcher(&launcher, &image);
        assert!(!refresh(&tree, &exe).unwrap(), "second start is a no-op");
        assert_eq!(
            launch_appimage_seen(&command, &receipt),
            format!("APPIMAGE={}\n", image.display()),
            "one launch, APPIMAGE = managed image"
        );

        // A foreign wrapper at the launcher path is never replaced.
        fs::write(&launcher, b"#!/bin/sh\necho mine\n").unwrap();
        assert!(!refresh(&tree, &exe).unwrap());
        assert_eq!(fs::read(&launcher).unwrap(), b"#!/bin/sh\necho mine\n");

        // An unowned image next to the tree is not a managed install.
        seed_pre_f1_launcher(&image);
        fs::remove_file(image.with_file_name(".appimage-owner")).unwrap();
        assert!(!refresh(&tree, &exe).unwrap());
        assert!(!fs::read_to_string(&launcher)
            .unwrap()
            .contains("export APPIMAGE=\"$target\""));
    }

    /// #4018: the launcher written by builds ≤ 8597 (`launcher v1`, no
    /// `runtime_exec`) is ours. The first ordinary start through it, and
    /// an explicit refresh, replace it with the current one.
    #[test]
    fn v1_launcher_from_builds_before_3910_is_refreshed() {
        if crate::tests::run_in_child(
            "recovery::f5_launcher_refresh_tests::v1_launcher_from_builds_before_3910_is_refreshed",
        ) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let download = home.path().join("download.AppImage");
        executable(&download, b"#!/bin/sh\nexit 42\n");
        let image = crate::installation::install(home.path(), &download, 7547).unwrap();
        let launcher = launcher_path(&image);
        let seed_v1 = || {
            let v1 = launcher_script(&image)
                .unwrap()
                .replace(
                    "# Okilum managed AppImage launcher v2",
                    "# Okilum managed AppImage launcher v1",
                )
                .replace("runtime_exec \"$@\"", "exec \"$target\" \"$@\"");
            assert!(v1.starts_with(LEGACY_LAUNCHER_HEADER));
            fs::write(&launcher, &v1).unwrap();
            fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        };

        seed_v1();
        assert!(crate::installation::refresh_managed_launcher(&image).unwrap());
        assert_current_launcher(&launcher, &image);

        // An ordinary managed start (FUSE mount, APPIMAGE = managed image).
        seed_v1();
        crate::installation::install(home.path(), &image, 7547).unwrap();
        assert_current_launcher(&launcher, &image);

        // Any other header is still a user's own wrapper.
        let foreign = "#!/bin/sh\n# Okilum managed AppImage launcher v0\nexit 0\n";
        fs::write(&launcher, foreign).unwrap();
        assert!(!crate::installation::refresh_managed_launcher(&image).unwrap());
        assert_eq!(fs::read_to_string(&launcher).unwrap(), foreign);
    }
}
