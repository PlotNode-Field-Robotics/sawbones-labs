#!/bin/bash -p
# setup-agent-access.sh: lock the agent's login down to the "three doors" (#328).
#
#   setup-agent-access.sh [--dry-run] [--with-polkit-deny] AGENT_PUBLIC_KEY_FILE
#   setup-agent-access.sh --remove [--dry-run] [--force]
#
# Run by the owner, as root, on the brain, AFTER bring-up. Bring-up itself keeps
# the "saw" user with full root; this script never touches it.
#
# Install (idempotent: run it again any time):
#   - the user "sawagent": a home, a normal shell, NO supplementary group, a
#     locked password; refused if it already exists in any group of its own
#     making or any sudoers rule other than the one this kit installs;
#   - its public key (no forwarding, no user rc), kept root-only in /etc/sawbones/agent.pub,
#     NOT where sshd reads it: sshd reads /run/saw-agent-keys/%u for this user only (a tmpfs),
#     and saw-ctl puts the key there only after a clean close, a clean sweep or agent-unlock
#     (this script ends by running the sweep, so the first login works), and removes it at the
#     start of every close and at every boot;
#   - a Match User block in /etc/ssh/sshd_config.d/ (validated with sshd -t and
#     checked with sshd -T for this user; the previous state is restored if
#     either fails);
#   - the kernel device filter: a closed DevicePolicy on the user's slice;
#   - /usr/local/sbin/saw-ctl and /etc/sudoers.d/sawbones-agent (validated with
#     visudo -cf before it is moved into place);
#   - the boot unit that removes any stale root rule before sshd accepts logins (the
#     only unit sshd waits for), and the sweep unit that finishes an interrupted close;
#   - cron and at denied for the user, lingering off, optional polkit deny rule;
#   - a record of everything installed, used by --remove.
# Remove: ends any open window and the user's processes, then removes ONLY what
# the record lists.
#
# Not done here, on purpose: it never creates a key, never touches the "saw"
# user, never installs a build. The kit directory it runs from must be root-owned
# and not writable by anyone else (it refuses otherwise): copy it there first.
#
# The block between BEGIN-CONSTANTS and END-CONSTANTS is the only thing the
# test harness (ci/test_agent_access.sh) rewrites. The values match
# saw-access.env (the test checks that).

set -euo pipefail
set -f
umask 077
IFS=$' \t\n'
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH
export LC_ALL=C
unset BASH_ENV ENV CDPATH GLOBIGNORE LD_PRELOAD LD_LIBRARY_PATH 2>/dev/null || true

# BEGIN-CONSTANTS
readonly REQUIRE_EUID=0
readonly ROOT_UID=0
readonly TRUST_ANCHOR=""
readonly AGENT_USER=sawagent
readonly AGENT_HOME=/home/sawagent
readonly SAW_CTL_DEST=/usr/local/sbin/saw-ctl
readonly SUDOERS_MAIN=/etc/sudoers
readonly SUDOERS_DIR=/etc/sudoers.d
readonly SUDOERS_DEST=/etc/sudoers.d/sawbones-agent
readonly SSH_DIR=/etc/ssh
readonly SSHD_DIR=/etc/ssh/sshd_config.d
readonly SSHD_SNIPPET=/etc/ssh/sshd_config.d/50-sawbones-agent.conf
readonly SSHD_CONFIG=/etc/ssh/sshd_config
readonly KEY_STORE_DIR=/etc/sawbones
readonly KEY_STORE=/etc/sawbones/agent.pub
readonly KEY_PUB_DIR=/run/saw-agent-keys
readonly KEY_PUB_FILE=/run/saw-agent-keys/sawagent
readonly KEY_PUB_PATTERN=/run/saw-agent-keys/%u
readonly MARKER_DIR=/var/lib/sawbones-window
readonly CRON_DENY=/etc/cron.deny
readonly AT_DENY=/etc/at.deny
readonly CRON_ALLOW=/etc/cron.allow
readonly AT_ALLOW=/etc/at.allow
readonly CRONTAB_FILE=/var/spool/cron/crontabs/sawagent
readonly LINGER_FILE=/var/lib/systemd/linger/sawagent
readonly POLKIT_RULE=/etc/polkit-1/rules.d/49-sawbones-agent-deny.rules
readonly POLKIT_DIR=/etc/polkit-1/rules.d
readonly SYSTEMD_DIR=/etc/systemd/system
readonly BOOT_UNIT_NAME=saw-maint-boot.service
readonly SSHD_RECORD=/etc/sawbones/sshd-config.sha256
readonly BOOT_UNIT_DEST=/etc/systemd/system/saw-maint-boot.service
readonly GRANT_DIR=/run/saw-grant
readonly SWEEP_UNIT_NAME=saw-maint-sweep.service
declare -a SOFT_REBOOT_UNITS=(systemd-soft-reboot.service soft-reboot.target)
readonly SWEEP_UNIT_DEST=/etc/systemd/system/saw-maint-sweep.service
readonly SLICE_DROPIN_NAME=50-sawbones-agent.conf
readonly MAINT_DIR=/var/lib/sawbones-maint
readonly RECORD=/var/lib/sawbones-maint/installed
readonly RUN_SYSTEMD=/run/systemd/system
readonly PAM_SSHD=/etc/pam.d/sshd
readonly PAM_COMMON_SESSION=/etc/pam.d/common-session
readonly VARLIB_DIR=/var/lib
readonly P_USERADD=/usr/sbin/useradd
readonly P_USERDEL=/usr/sbin/userdel
readonly P_USERMOD=/usr/sbin/usermod
readonly P_ID=/usr/bin/id
readonly P_SUDO=/usr/bin/sudo
readonly P_VISUDO=/usr/sbin/visudo
readonly P_SSHD=/usr/sbin/sshd
readonly P_KEYGEN=/usr/bin/ssh-keygen
readonly P_SYSTEMCTL=/usr/bin/systemctl
readonly P_LOGINCTL=/usr/bin/loginctl
readonly P_GETCAP=/usr/sbin/getcap
readonly P_FINDMNT=/usr/bin/findmnt
readonly P_FLOCK=/usr/bin/flock
readonly P_LOGGER=/usr/bin/logger
readonly P_PKILL=/usr/bin/pkill
readonly P_INSTALL=/usr/bin/install
readonly P_STAT=/usr/bin/stat
readonly P_MV=/usr/bin/mv
readonly P_RM=/usr/bin/rm
readonly P_RMDIR=/usr/bin/rmdir
readonly P_MKDIR=/usr/bin/mkdir
readonly P_MKTEMP=/usr/bin/mktemp
readonly P_CHMOD=/usr/bin/chmod
readonly P_SORT=/usr/bin/sort
readonly P_GREP=/usr/bin/grep
readonly P_FIND=/usr/bin/find
readonly P_WC=/usr/bin/wc
readonly P_CMP=/usr/bin/cmp
readonly P_READLINK=/usr/bin/readlink
# END-CONSTANTS

DRY=0
POLKIT=0
REMOVE=0
FORCE=0
KEYFILE=""
OK=0
UNIT_WAS_ENABLED=0
CREATED_USER=0
RB_DIR=""
RB_N=0
declare -a RECORD_LINES=()
declare -a ROLLBACK=()

die() { printf 'setup-agent-access: %s\n' "$1" >&2; exit "${2:-1}"; }
say() { printf '%s\n' "$*"; }
plan() { printf 'would: %s\n' "$*"; }
usage() {
    printf '%s\n' 'usage: setup-agent-access.sh [--dry-run] [--with-polkit-deny] AGENT_PUBLIC_KEY_FILE' \
        '       setup-agent-access.sh --remove [--dry-run] [--force]' >&2
    exit 2
}

trust_path() { # PATH: no symlink on it, every component root-owned, none group/other-writable
    local p=$1 cur=$TRUST_ANCHOR comp st own mode
    local -a comps
    case "$p" in "$TRUST_ANCHOR"/*) ;; *) return 1 ;; esac
    IFS=/ read -r -a comps <<<"${p#"$TRUST_ANCHOR"}"
    for comp in "${comps[@]}"; do
        [ -n "$comp" ] || continue
        cur="$cur/$comp"
        [ ! -L "$cur" ] || return 1
        [ -e "$cur" ] || return 1
        st=$("$P_STAT" -c '%u %a' -- "$cur") || return 1
        own=${st%% *}
        mode=${st##* }
        [ "$own" = "$ROOT_UID" ] || return 1
        [[ $mode =~ ^[0-7]{3,4}$ ]] || return 1
        [ $((8#$mode & 8#022)) -eq 0 ] || return 1
    done
    return 0
}
need_trusted_dir() { if ! { trust_path "$1" && [ -d "$1" ]; }; then die "refused: $1 is missing, a symbolic link, or writable by someone other than root"; fi; }
need_trusted_file() { if ! { trust_path "$1" && [ -f "$1" ]; }; then die "refused: $1 is missing, a symbolic link, or writable by someone other than root"; fi; }

# ---- arguments --------------------------------------------------------------

while [ "$#" -gt 0 ]; do
    case "$1" in
    --dry-run) DRY=1 ;;
    --with-polkit-deny) POLKIT=1 ;;
    --remove) REMOVE=1 ;;
    --force) FORCE=1 ;;
    -*) usage ;;
    *) [ -z "$KEYFILE" ] || usage; KEYFILE=$1 ;;
    esac
    shift
done
if [ "$REMOVE" = 1 ]; then
    if [ -n "$KEYFILE" ] || [ "$POLKIT" = 1 ]; then usage; fi
else
    [ "$FORCE" = 0 ] || usage
    [ -n "$KEYFILE" ] || usage
fi
if [ "$DRY" = 0 ] && [ "$EUID" -ne "$REQUIRE_EUID" ]; then die "must run as root (or add --dry-run)" 2; fi

HERE=$(cd "$(dirname "$0")" && pwd -P)

# ---- helpers that change things --------------------------------------------

# undo_entry LINE: undo one recorded change that is not a plain file (used by
# --remove and by the rollback of a failed install).
undo_entry() {
    local line=$1 kind rest path created home
    kind=${line%% *}
    rest=${line#* }
    case "$kind" in
    line)
        # line FILE|TEXT|created-or-appended
        path=${rest%%|*}
        rest=${rest#*|}
        created=${rest##*|}
        rest=${rest%|*}
        if [ "$created" = created ]; then
            "$P_RM" -f -- "$path"
        elif [ -f "$path" ]; then
            # the same owner and mode as the file had (a rewrite under umask 077 would leave 0600)
            "$P_GREP" -vxF -- "$rest" "$path" >"$path.saw-tmp" || true
            "$P_CHMOD" --reference="$path" -- "$path.saw-tmp"
            "$P_MV" -f -- "$path.saw-tmp" "$path"
        fi
        ;;
    dir)
        # the maintenance directory is removed as a whole by --remove, last
        [ "$rest" = "$MAINT_DIR" ] || "$P_RMDIR" -- "$rest" 2>/dev/null || say "note: $rest is not empty; left in place"
        ;;
    unit) "$P_SYSTEMCTL" disable "$rest" >/dev/null 2>&1 || true ;;
    mask) "$P_SYSTEMCTL" unmask "$rest" >/dev/null 2>&1 || true ;;
    user)
        created=${rest%% *}
        home=${rest#* }
        if [ "$created" = created ]; then
            "$P_USERDEL" -r "$AGENT_USER" >/dev/null 2>&1 || say "note: could not remove the user"
            say "removed user $AGENT_USER and its home $home"
        else
            say "left the existing user $AGENT_USER in place (it was not created by this script)"
        fi
        ;;
    esac
}

rollback() {
    local i entry n dest existed
    [ -n "$RB_DIR" ] || return 0
    for ((i = ${#ROLLBACK[@]} - 1; i >= 0; i--)); do
        entry=${ROLLBACK[$i]}
        n=${entry%%|*}
        entry=${entry#*|}
        dest=${entry%%|*}
        existed=${entry#*|}
        if [ "$existed" = 1 ]; then "$P_MV" -f -- "$RB_DIR/$n" "$dest" 2>/dev/null || true; else "$P_RM" -f -- "$dest" 2>/dev/null || true; fi
    done
    for ((i = ${#RECORD_LINES[@]} - 1; i >= 0; i--)); do
        case "${RECORD_LINES[$i]}" in
        file\ *) ;;
        unit\ *)
            # R364-4: a unit that was already enabled before this run stays enabled. A rollback must
            # never leave less protection than the run started with.
            [ "$UNIT_WAS_ENABLED" = 1 ] || undo_entry "${RECORD_LINES[$i]}" >/dev/null
            ;;
        *) undo_entry "${RECORD_LINES[$i]}" >/dev/null ;;
        esac
    done
    if [ "$UNIT_WAS_ENABLED" = 1 ]; then "$P_SYSTEMCTL" enable "$BOOT_UNIT_NAME" "$SWEEP_UNIT_NAME" >/dev/null 2>&1 || true; fi
    if [ "$CREATED_USER" = 1 ]; then "$P_USERDEL" -r "$AGENT_USER" >/dev/null 2>&1 || true; fi
    if [ ! -e "$RECORD" ]; then "$P_RMDIR" -- "$MAINT_DIR" 2>/dev/null || true; fi
    reload_sshd quiet || true
    "$P_SYSTEMCTL" daemon-reload >/dev/null 2>&1 || true
}
finish() {
    local s=$?
    if [ "$s" -ne 0 ] && [ "$OK" = 0 ] && [ "$DRY" = 0 ] && [ "$REMOVE" = 0 ]; then
        say "setup-agent-access: FAILED; restoring the previous state"
        rollback
    fi
    [ -z "$RB_DIR" ] || "$P_RM" -rf -- "$RB_DIR"
    exit "$s"
}

# put_file SRC DEST MODE: install a root-owned file atomically; remember the old one.
put_file() {
    local src=$1 dest=$2 mode=$3 tmp n oldmode
    if [ "$DRY" = 1 ]; then plan "install $dest (mode $mode)"; return 0; fi
    if [ -L "$dest" ]; then die "refused: $dest is a symbolic link"; fi
    n=$RB_N
    RB_N=$((RB_N + 1))
    if [ -e "$dest" ]; then
        # the backup keeps the mode of the file (a rollback must put back an executable saw-ctl as executable)
        oldmode=$("$P_STAT" -c %a -- "$dest")
        [[ $oldmode =~ ^[0-7]{3,4}$ ]] || die "refused: cannot read the mode of $dest"
        "$P_INSTALL" -m "$oldmode" -- "$dest" "$RB_DIR/$n"
        ROLLBACK+=("$n|$dest|1")
    else
        ROLLBACK+=("$n|$dest|0")
    fi
    tmp=$("$P_MKTEMP" "${dest%/*}/.saw-tmp.XXXXXX")
    "$P_INSTALL" -m "$mode" -- "$src" "$tmp"
    "$P_MV" -T -- "$tmp" "$dest"
    RECORD_LINES+=("file $dest")
}

# put_text TEXT DEST MODE
put_text() {
    local tmp
    if [ "$DRY" = 1 ]; then plan "install $2 (mode $3)"; return 0; fi
    tmp=$("$P_MKTEMP" "$RB_DIR/text.XXXXXX")
    printf '%s' "$1" >"$tmp"
    put_file "$tmp" "$2" "$3"
}

unit_name() {
    if "$P_SYSTEMCTL" cat ssh.service >/dev/null 2>&1; then printf 'ssh.service'; else printf 'sshd.service'; fi
}
# ssh_unit_ids: the real names (systemctl show -p Id) of the ssh units that are
# loaded, once each, space separated. sshd.service is an alias of ssh.service on
# Debian and Ubuntu; enabling "against" the alias would not name the real unit.
ssh_unit_ids() {
    local n id st seen=" "
    for n in ssh.service sshd.service ssh.socket sshd.socket; do
        st=$("$P_SYSTEMCTL" show -p LoadState --value "$n" 2>/dev/null || true)
        [ "$st" = loaded ] || continue
        id=$("$P_SYSTEMCTL" show -p Id --value "$n" 2>/dev/null || true)
        [[ $id =~ ^[A-Za-z0-9_.@:-]+\.(service|socket)$ ]] || continue
        case "$seen" in *" $id "*) ;; *) seen="$seen$id "; printf '%s ' "$id" ;; esac
    done
}
reload_sshd() { # [quiet]
    local u
    u=$(unit_name)
    if "$P_SYSTEMCTL" is-active --quiet "$u"; then
        "$P_SYSTEMCTL" reload "$u" || return 1
    elif [ "${1:-}" != quiet ]; then
        say "note: $u is not running; it reads the new configuration when it starts"
    fi
    return 0
}

# ---- sudoers policy as sudo itself reports it -------------------------------

# policy_commands: the commands sudo says the agent may run, one per line, sorted.
policy_commands() {
    local out line cmd on=0
    out=$("$P_SUDO" -n -l -U "$AGENT_USER" 2>&1 || true)
    while IFS= read -r line; do
        case "$line" in
        *"may run the following commands"*) on=1; continue ;;
        esac
        [ "$on" = 1 ] || continue
        [[ $line =~ ^[[:space:]]+\([^\)]*\)[[:space:]]+(.*)$ ]] || continue
        cmd=${BASH_REMATCH[1]}
        while [[ $cmd =~ ^[A-Z_]+:[[:space:]]+(.*)$ ]]; do cmd=${BASH_REMATCH[1]}; done
        printf '%s\n' "$cmd"
    done <<<"$out" | "$P_SORT"
}
expected_commands() {
    local line
    while IFS= read -r line; do
        [[ $line =~ ^sawagent\ ALL=\(root\)\ NOPASSWD:\ (.*)$ ]] && printf '%s\n' "${BASH_REMATCH[1]}"
    done <"$HERE/sawbones-agent.sudoers" | "$P_SORT"
}

# check_sudo_capability (R364-23): the CAPABILITY is checked, not a name. `sudo -V` and `visudo -V`
# must both report classic (C) sudo, the same version, at least 1.9.10: the kit's sudoers file uses
# argument regular expressions (1.9.10), NOTAFTER and @includedir. sudo-rs (the default sudo on Ubuntu
# 25.10 and later, and on the ubuntu-latest runner image) reports "sudo-rs 0.2.x" and refuses the file.
# The same check is in saw-ctl, before every grant (the alternatives can be switched after the install).
check_sudo_capability() {
    local s="" v="" sv vv maj min pat
    IFS= read -r s < <("$P_SUDO" -V 2>/dev/null || true) || true
    IFS= read -r v < <("$P_VISUDO" -V 2>/dev/null || true) || true
    s=${s//[^ -~]/?}
    v=${v//[^ -~]/?}
    if [[ $s =~ ^Sudo\ version\ ([0-9]+)\.([0-9]+)\.([0-9]+)([A-Za-z0-9]*)$ ]]; then
        sv="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.${BASH_REMATCH[3]}${BASH_REMATCH[4]}"
        maj=${BASH_REMATCH[1]}
        min=${BASH_REMATCH[2]}
        pat=${BASH_REMATCH[3]}
    else
        die "refused: this machine's sudo is not classic (C) sudo 1.9.10 or newer: \"sudo -V\" says \"${s:0:80}\". The kit's sudoers file needs classic sudo (sudo-rs refuses it). On Ubuntu 25.10 or later: install sudo.ws and select it with update-alternatives, for both sudo and visudo."
    fi
    if [[ $v =~ ^visudo\ version\ ([0-9]+)\.([0-9]+)\.([0-9]+)([A-Za-z0-9]*)$ ]]; then
        vv="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.${BASH_REMATCH[3]}${BASH_REMATCH[4]}"
    else
        die "refused: this machine's visudo is not classic (C) visudo: \"visudo -V\" says \"${v:0:80}\" (sudo says \"$sv\"). sudo and visudo must be the same classic implementation."
    fi
    [ "$sv" = "$vv" ] || die "refused: sudo ($sv) and visudo ($vv) are not the same implementation and version; select one classic sudo for both"
    if [ "$maj" -lt 1 ] || { [ "$maj" -eq 1 ] && { [ "$min" -lt 9 ] || { [ "$min" -eq 9 ] && [ "$pat" -lt 10 ]; }; }; }; then
        die "refused: sudo $sv is older than 1.9.10; the kit's sudoers file needs argument regular expressions (sudo 1.9.10 or newer)"
    fi
}

# ---- remove -----------------------------------------------------------------

do_remove() {
    local line path sawctl_ok=0 i held
    local -a rec
    if [ ! -d "$MAINT_DIR" ]; then die "refused: no install record at $RECORD; this script removes only what it recorded and will not guess"; fi
    need_trusted_dir "$MAINT_DIR"
    if [ ! -f "$RECORD" ] || [ -L "$RECORD" ]; then die "refused: no install record at $RECORD; this script removes only what it recorded and will not guess"; fi
    trust_path "$RECORD" || die "refused: the install record is not trusted"
    # R364-33: --remove deletes the hold, the window marker and the opening manifest, and a reinstall afterwards
    # would end with a sweep that finds nothing and opens the agent: no signed unlock. So it refuses while any of
    # them exists, unless --force.
    held=""
    if [ -e "$MAINT_DIR/agent-hold" ] || [ -L "$MAINT_DIR/agent-hold" ]; then held="${held:+$held, }the agent hold ($MAINT_DIR/agent-hold)"; fi
    if [ -e "$MARKER_DIR/open" ] || [ -L "$MARKER_DIR/open" ]; then held="${held:+$held, }a window marker ($MARKER_DIR/open)"; fi
    if [ -e "$MAINT_DIR/manifest-before" ] || [ -L "$MAINT_DIR/manifest-before" ]; then held="${held:+$held, }an interrupted window's opening manifest ($MAINT_DIR/manifest-before)"; fi
    if [ -n "$held" ]; then
        if [ "$FORCE" = 0 ]; then
            die "refused: the kit holds the agent's login shut ($held). Removing the kit deletes those records, and a reinstall would then open the agent without the owner's signed unlock. Clear the hold first (saw-ctl unlock-open, or as root saw-ctl agent-unlock), or run this again with --force to discard them"
        fi
        say "--force: discarding $held. The kit's record that the agent's login was shut is gone for good: a reinstall will open the agent as on a fresh machine, with no signed unlock. Reflash instead of reinstalling if you do not trust what the last window did."
    fi
    if [ "$DRY" = 1 ]; then
        while IFS= read -r line; do plan "remove (recorded) $line"; done <"$RECORD"
        return 0
    fi
    # End any open window and the agent's processes first.
    if [ -x "$SAW_CTL_DEST" ] && trust_path "$SAW_CTL_DEST"; then
        "$SAW_CTL_DEST" maint-close-forced || say "note: maint-close-forced reported a problem"
        sawctl_ok=1
    fi
    if [ "$sawctl_ok" = 0 ]; then "$P_RM" -f -- "$SUDOERS_DIR/zz-sawbones-maint-window" /run/saw-grant/saw-window /run/sawbones/sudoers.d/saw-window /run/sawbones/maintenance; fi
    # the published key goes first: nothing may log in as the agent while the kit is taken apart
    "$P_RM" -rf -- "$KEY_PUB_DIR"
    "$P_PKILL" -KILL -u "$AGENT_USER" >/dev/null 2>&1 || true
    # The kit is going: an account it locked (account expiry) is given back as an ordinary account
    # (a user the kit created is deleted below anyway). An expiry the owner had set by hand is not restored.
    "$P_USERMOD" --expiredate "" "$AGENT_USER" >/dev/null 2>&1 || true
    "$P_RM" -rf -- "$GRANT_DIR"
    "$P_SYSTEMCTL" disable "$BOOT_UNIT_NAME" "$SWEEP_UNIT_NAME" >/dev/null 2>&1 || true
    mapfile -t rec <"$RECORD"
    # Newest first: files before the directories that hold them.
    for ((i = ${#rec[@]} - 1; i >= 0; i--)); do
        line=${rec[$i]}
        case "$line" in
        file\ *)
            path=${line#file }
            if [ -L "$path" ]; then say "note: $path is now a symbolic link; removing the link only"; fi
            "$P_RM" -f -- "$path"
            ;;
        '#'* | '') ;;
        *) undo_entry "$line" ;;
        esac
    done
    "$P_RM" -f -- "$RECORD"
    # Everything in the maintenance directory was made by this kit.
    if [ -d "$MAINT_DIR" ] && [ ! -L "$MAINT_DIR" ]; then "$P_RM" -rf -- "$MAINT_DIR"; fi
    if [ -d "$MARKER_DIR" ] && [ ! -L "$MARKER_DIR" ]; then "$P_RM" -rf -- "$MARKER_DIR"; fi
    reload_sshd || say "note: sshd could not be reloaded"
    "$P_SYSTEMCTL" daemon-reload
    say "removed: everything the record listed"
}

# ---- install ----------------------------------------------------------------

check_key() {
    local line type blob
    if [ ! -f "$KEYFILE" ] || [ -L "$KEYFILE" ]; then die "refused: the key must be a regular file"; fi
    [ "$("$P_WC" -c <"$KEYFILE")" -le 2048 ] || die "refused: the key file is too large"
    [ "$("$P_WC" -l <"$KEYFILE")" -le 1 ] || die "refused: the key file must hold exactly one public key"
    IFS= read -r line <"$KEYFILE" || true
    [[ $line =~ ^(ssh-ed25519|sk-ssh-ed25519@openssh\.com|ecdsa-sha2-nistp256|sk-ecdsa-sha2-nistp256@openssh\.com|ssh-rsa)\ ([A-Za-z0-9+/]+=*)(\ [ -~]*)?$ ]] ||
        die "refused: the file is not one plain public key line (options are not accepted; the kit adds its own)"
    type=${BASH_REMATCH[1]}
    blob=${BASH_REMATCH[2]}
    "$P_KEYGEN" -l -f "$KEYFILE" >/dev/null 2>&1 || die "refused: ssh-keygen does not accept the key"
    KEY_LINE="no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc $type $blob"
}

check_existing_user() {
    local uid gids names
    if ! "$P_ID" -u "$AGENT_USER" >/dev/null 2>&1; then
        USER_EXISTS=0
        return 0
    fi
    USER_EXISTS=1
    uid=$("$P_ID" -u "$AGENT_USER")
    [[ $uid =~ ^[1-9][0-9]{0,9}$ ]] || die "refused: $AGENT_USER has uid $uid (not an ordinary user)"
    names=$("$P_ID" -Gn "$AGENT_USER")
    [ "$names" = "$AGENT_USER" ] || die "refused: $AGENT_USER is in groups other than its own ($names); remove it from them first"
    gids=$("$P_ID" -G "$AGENT_USER")
    [ "$gids" = "$("$P_ID" -g "$AGENT_USER")" ] || die "refused: $AGENT_USER has supplementary groups"
}

check_sudoers_literal() {
    local f line
    # (find, not a glob: this script runs with globbing off)
    while IFS= read -r -d '' f; do
        [ "$f" != "$SUDOERS_DEST" ] || continue
        while IFS= read -r line || [ -n "$line" ]; do
            case "$line" in '#'* | '') continue ;; esac
            case "$line" in *"$AGENT_USER"*) die "refused: $AGENT_USER appears in $f; remove that rule first" ;; esac
        done <"$f"
    done < <("$P_FIND" "$SUDOERS_DIR" -maxdepth 1 -type f -print0; printf '%s\0' "$SUDOERS_MAIN")
}

# check_sshd_global: settings OpenSSH allows only globally (not inside a Match
# block), which the limits rely on. They are CHECKED here, never changed: this
# script does not rewrite the owner's own sshd configuration.
check_sshd_global() {
    local out want k line
    out=$("$P_SSHD" -T 2>&1) || die "refused: sshd -T failed: $out"
    for want in 'strictmodes yes' 'permituserenvironment no' 'usepam yes'; do
        k=0
        while IFS= read -r line; do [ "$line" = "$want" ] && k=1; done <<<"$out"
        [ "$k" = 1 ] || die "refused: sshd's global setting is not \"$want\"; set it in $SSHD_CONFIG (or a file it includes before this kit) and run this again"
    done
}
# check_pam_systemd: SSH sessions must be put in the user's slice by pam_systemd,
# or the device filter on that slice would never apply to them.
check_pam_systemd() {
    local f line found=0
    for f in "$PAM_SSHD" "$PAM_COMMON_SESSION"; do
        [ -f "$f" ] || continue
        while IFS= read -r line || [ -n "$line" ]; do
            case "$line" in '#'*) continue ;; esac
            case "$line" in session*pam_systemd.so*) found=1 ;; esac
        done <"$f"
    done
    [ "$found" = 1 ] || die "refused: pam_systemd is not in the SSH session stack ($PAM_SSHD, $PAM_COMMON_SESSION): SSH sessions would not enter the user's slice and the device filter would not apply"
}

do_install() {
    local uid sl_dir sl_file slice_changed=1 sshd_out ssh_units boot_text line
    check_key
    check_sudo_capability
    for p in "$P_USERADD" "$P_USERMOD" "$P_SUDO" "$P_VISUDO" "$P_SSHD" "$P_KEYGEN" "$P_SYSTEMCTL" "$P_GETCAP" "$P_FINDMNT" "$P_FLOCK" "$P_LOGGER" "$P_INSTALL"; do
        [ -x "$p" ] || die "refused: $p is missing (needed by the kit)"
    done
    [ -d "$RUN_SYSTEMD" ] || { [ "$DRY" = 1 ] || die "refused: systemd is not the running init"; }
    # The kit, and every directory this script writes into, must be trusted.
    need_trusted_dir "$HERE"
    for f in saw-ctl sawbones-agent.sudoers 50-sawbones-agent.conf sawbones-agent-slice.conf saw-maint-boot.service saw-maint-sweep.service 49-sawbones-agent-deny.rules; do
        need_trusted_file "$HERE/$f"
    done
    for d in "$SUDOERS_DIR" "$SSH_DIR" "$SYSTEMD_DIR" "${SAW_CTL_DEST%/*}" "$VARLIB_DIR"; do need_trusted_dir "$d"; done
    [ -d "$SSHD_DIR" ] || die "refused: $SSHD_DIR is missing (this sshd does not read drop-ins; add Include by hand first)"
    need_trusted_dir "$SSHD_DIR"
    check_program_dirs
    check_existing_user
    check_sudoers_literal
    if [ -e "$CRONTAB_FILE" ]; then die "refused: $AGENT_USER already has a crontab ($CRONTAB_FILE); remove it first"; fi
    for f in "$CRON_ALLOW" "$AT_ALLOW"; do
        if [ -f "$f" ] && "$P_GREP" -qxF -- "$AGENT_USER" "$f"; then die "refused: $AGENT_USER is listed in $f"; fi
    done
    if [ "$DRY" = 1 ]; then
        plan "check sshd's global settings (strictmodes, permituserenvironment, usepam), every sshd Match block that could apply to $AGENT_USER, and pam_systemd in the SSH session stack"
        if [ "$USER_EXISTS" = 1 ]; then plan "keep the existing user $AGENT_USER (it is in no other group)"; else plan "create user $AGENT_USER (home $AGENT_HOME, bash, no supplementary group, locked password)"; fi
        put_file x "$KEY_STORE" 0600
        put_file x "$SSHD_SNIPPET" 0644
        plan "install the device filter drop-in user-<uid>.slice.d/$SLICE_DROPIN_NAME and daemon-reload"
        put_file x "$SAW_CTL_DEST" 0755
        put_file x "$SUDOERS_DEST" 0440
        put_file x "$BOOT_UNIT_DEST" 0644
        put_file x "$SWEEP_UNIT_DEST" 0644
        plan "enable $BOOT_UNIT_NAME (required by the real ssh unit names, found with systemctl show -p Id) and $SWEEP_UNIT_NAME"
        plan "deny cron and at for $AGENT_USER, linger off"
        if [ "$POLKIT" = 1 ]; then put_file x "$POLKIT_RULE" 0644; fi
        plan "record everything in $RECORD"
        plan "mask systemd-soft-reboot.service and soft-reboot.target (a soft reboot keeps /run; saw-ctl maint-open refuses while they are not masked)"
        plan "start $BOOT_UNIT_NAME once now (so that a later restart of ssh in this boot does not lock the agent again)"
        plan "run saw-ctl maint-sweep, which publishes the key under /run/saw-agent-keys when nothing is pending"
        return 0
    fi
    # Before anything is installed: the policy for this user is empty, or exactly ours.
    if [ "$USER_EXISTS" = 1 ]; then
        if [ -e "$SUDOERS_DEST" ]; then
            [ "$(policy_commands)" = "$(expected_commands)" ] || die "refused: sudo reports rules for $AGENT_USER that are not this kit's"
        else
            [ -z "$(policy_commands)" ] || die "refused: sudo already grants $AGENT_USER commands (from a rule that does not name it, such as ALL or a group)"
        fi
    fi

    check_sshd_global
    check_pam_systemd
    if "$P_SYSTEMCTL" is-enabled --quiet "$BOOT_UNIT_NAME" >/dev/null 2>&1; then UNIT_WAS_ENABLED=1; fi

    RB_DIR=$("$P_MKTEMP" -d)
    trap finish EXIT
    ensure_maint_dir

    # 1. the user
    if [ "$USER_EXISTS" = 0 ]; then
        "$P_USERADD" --create-home --home-dir "$AGENT_HOME" --shell /bin/bash --user-group "$AGENT_USER"
        CREATED_USER=1
        "$P_USERMOD" --password '*' "$AGENT_USER"
        RECORD_LINES+=("user created $AGENT_HOME")
    else
        RECORD_LINES+=("user existing $AGENT_HOME")
    fi
    [ "$("$P_ID" -Gn "$AGENT_USER")" = "$AGENT_USER" ] || die "the new user is in other groups ($("$P_ID" -Gn "$AGENT_USER"))"
    uid=$("$P_ID" -u "$AGENT_USER")
    [[ $uid =~ ^[1-9][0-9]{0,9}$ ]] || die "bad uid $uid"
    "$P_LOGINCTL" disable-linger "$AGENT_USER" >/dev/null 2>&1 || true
    [ ! -e "$LINGER_FILE" ] || die "lingering is on for $AGENT_USER and could not be turned off"

    # 2. cron and at: denied. (A cron job runs outside the user's slice.)
    deny_line "$CRON_DENY"
    deny_line "$AT_DENY"

    # 3. the key (root-only; saw-ctl publishes it for sshd) and the sshd block
    if [ ! -d "$KEY_STORE_DIR" ]; then "$P_MKDIR" -m 0755 -- "$KEY_STORE_DIR"; RECORD_LINES+=("dir $KEY_STORE_DIR"); fi
    need_trusted_dir "$KEY_STORE_DIR"
    if [ ! -d "$MARKER_DIR" ]; then "$P_MKDIR" -m 0700 -- "$MARKER_DIR"; RECORD_LINES+=("dir $MARKER_DIR"); fi
    need_trusted_dir "$MARKER_DIR"
    put_text "$KEY_LINE
" "$KEY_STORE" 0600
    put_file "$HERE/50-sawbones-agent.conf" "$SSHD_SNIPPET" 0644
    if ! sshd_out=$("$P_SSHD" -t 2>&1); then die "sshd -t refused the new configuration: $sshd_out"; fi
    check_sshd_match_blocks
    check_sshd_effective
    reload_sshd || die "sshd could not be reloaded"

    # 4. the device filter
    sl_dir="$SYSTEMD_DIR/user-$uid.slice.d"
    sl_file="$sl_dir/$SLICE_DROPIN_NAME"
    if [ ! -d "$sl_dir" ]; then "$P_MKDIR" -m 0755 -- "$sl_dir"; RECORD_LINES+=("dir $sl_dir"); fi
    need_trusted_dir "$sl_dir"
    if [ -f "$sl_file" ] && "$P_CMP" -s -- "$HERE/sawbones-agent-slice.conf" "$sl_file"; then slice_changed=0; fi
    put_file "$HERE/sawbones-agent-slice.conf" "$sl_file" 0644
    "$P_SYSTEMCTL" daemon-reload
    # Sessions that started before the filter existed would keep running without it.
    # (Only when the filter changed: an idempotent re-run does not log the agent out.)
    if [ "$slice_changed" = 1 ]; then "$P_LOGINCTL" terminate-user "$AGENT_USER" >/dev/null 2>&1 || true; fi

    # 5. saw-ctl, then the sudoers rule (validated first)
    put_file "$HERE/saw-ctl" "$SAW_CTL_DEST" 0755
    "$P_VISUDO" -cf "$HERE/sawbones-agent.sudoers" >/dev/null || die "visudo refused the sudoers file"
    put_file "$HERE/sawbones-agent.sudoers" "$SUDOERS_DEST" 0440
    "$P_VISUDO" -c >/dev/null || die "visudo -c refused the resulting sudoers configuration"
    [ "$(policy_commands)" = "$(expected_commands)" ] || die "sudo's report for $AGENT_USER is not exactly this kit's list"

    # 6. the boot unit (required by SSH) and the sweep unit (not)
    ssh_units=$(ssh_unit_ids)
    ssh_units=${ssh_units% }
    if [ -n "$ssh_units" ]; then
        boot_text=$(while IFS= read -r line || [ -n "$line" ]; do
            case "$line" in RequiredBy=*) printf 'RequiredBy=%s\n' "$ssh_units" ;; *) printf '%s\n' "$line" ;; esac
        done <"$HERE/saw-maint-boot.service")
        say "the boot unit is required by: $ssh_units"
    else
        boot_text=$(<"$HERE/saw-maint-boot.service")
        say "note: no ssh unit was found loaded; the boot unit keeps its default RequiredBy line"
    fi
    put_text "$boot_text
" "$BOOT_UNIT_DEST" 0644
    put_file "$HERE/saw-maint-sweep.service" "$SWEEP_UNIT_DEST" 0644
    "$P_SYSTEMCTL" daemon-reload
    "$P_SYSTEMCTL" enable "$BOOT_UNIT_NAME" "$SWEEP_UNIT_NAME" >/dev/null
    RECORD_LINES+=("unit $BOOT_UNIT_NAME")
    RECORD_LINES+=("unit $SWEEP_UNIT_NAME")
    # R364-41: systemctl soft-reboot keeps /run, so root could leave a drop-in under /run/systemd/system that stops the boot unit and
    # then soft-reboot past the close. The bench has no use for a soft reboot: both units are masked, and saw-ctl maint-open refuses
    # while either is not masked. (systemd 254 and later: soft-reboot.target pulls in systemd-soft-reboot.service.)
    for u in "${SOFT_REBOOT_UNITS[@]}"; do
        if [ "$("$P_SYSTEMCTL" show -p LoadState --value "$u" 2>/dev/null || true)" != masked ]; then
            "$P_SYSTEMCTL" mask "$u" >/dev/null || die "could not mask $u"
            RECORD_LINES+=("mask $u")
        fi
    done

    # 7. polkit, if asked
    if [ "$POLKIT" = 1 ]; then
        [ -d "$POLKIT_DIR" ] || die "refused: $POLKIT_DIR does not exist (polkit is not installed)"
        need_trusted_dir "$POLKIT_DIR"
        put_file "$HERE/49-sawbones-agent-deny.rules" "$POLKIT_RULE" 0644
    fi

    # R364-36: record the sshd configuration (a hash of sshd_config and sshd_config.d) as it is now; saw-ctl compares it at
    # every close, sweep, status and unlock, whatever client addresses sshd -T is asked about. It first checks the installed answers.
    "$SAW_CTL_DEST" sshd-record || die "the sshd configuration could not be recorded (sshd -T does not give the installed answers for $AGENT_USER)"
    RECORD_LINES+=("file $SSHD_RECORD")
    write_record
    OK=1
    say "installed: user $AGENT_USER (uid $uid), key, sshd block, device filter, saw-ctl, sudoers rule, boot unit"
    # The boot unit is started HERE, once, before the final sweep: ssh Requires it, and a unit that had not
    # run in this boot would otherwise be started by the first restart of ssh and lock the agent after the
    # sweep had opened it. The unit stays active (RemainAfterExit) after it has run, so a later start is a no-op.
    "$P_SYSTEMCTL" start "$BOOT_UNIT_NAME" || say "note: could not start $BOOT_UNIT_NAME now (it will run at the next boot)"
    # The key is published (copied under /run for sshd) by a sweep, and only when nothing is pending.
    # A refusal here (an earlier close that was not clean) is not an install failure: the login stays shut.
    "$SAW_CTL_DEST" maint-sweep || true
    if [ -f "$KEY_PUB_FILE" ] && [ ! -L "$KEY_PUB_FILE" ]; then
        say "the agent's key is published; log in with it:  ssh $AGENT_USER@<this brain>"
    else
        say "note: the agent's key is NOT published (see the line above); the agent cannot log in until the owner has run: saw-ctl maint-sweep (and, after reading its clean-up record, saw-ctl agent-unlock)"
    fi
    say "undo with:  $0 --remove"
}

ensure_maint_dir() {
    if [ ! -d "$MAINT_DIR" ]; then
        "$P_MKDIR" -m 0700 -- "$MAINT_DIR"
        RECORD_LINES+=("dir $MAINT_DIR")
    fi
    need_trusted_dir "$MAINT_DIR"
    [ "$("$P_STAT" -c %a -- "$MAINT_DIR")" = 700 ] || die "refused: $MAINT_DIR is not mode 0700"
}

# deny_line FILE: put the user's name in a cron/at deny file.
deny_line() {
    local f=$1
    if [ -L "$f" ]; then die "refused: $f is a symbolic link"; fi
    if [ -f "$f" ]; then
        if ! "$P_GREP" -qxF -- "$AGENT_USER" "$f"; then
            printf '%s\n' "$AGENT_USER" >>"$f"
            RECORD_LINES+=("line $f|$AGENT_USER|appended")
        fi
    else
        printf '%s\n' "$AGENT_USER" >"$f"
        "$P_CHMOD" 0644 "$f"
        RECORD_LINES+=("line $f|$AGENT_USER|created")
    fi
}

# ---- R364-10: Match blocks that could override the limits for this user --------

# The sshd keywords this kit's limits rely on (lower case). A Match block that could
# apply to the agent and sets one of them is refused, whatever its address.
readonly MB_KEYS=" allowtcpforwarding allowagentforwarding allowstreamlocalforwarding x11forwarding permittunnel gatewayports permituserrc passwordauthentication kbdinteractiveauthentication pubkeyauthentication disableforwarding authenticationmethods authorizedkeysfile authorizedkeyscommand authorizedkeyscommanduser authorizedprincipalsfile authorizedprincipalscommand authorizedprincipalscommanduser trustedusercakeys chrootdirectory forcecommand permitopen permitlisten permitrootlogin permittty revokedkeys "
MB_BAD=()
MB_REFUSE=()
MB_OURS=0
MB_ACTIVE=0

# mb_glob NAME PATTERN: sshd's pattern match (* and ? only).
mb_glob() {
    local re=${2//[^A-Za-z0-9_.*?-]/}
    [ "$re" = "$2" ] || return 1
    re=${re//./\\.}
    re=${re//\*/.*}
    re=${re//\?/.}
    [[ $1 =~ ^${re}$ ]]
}

# mb_list_matches NAME LIST: success when the comma-separated pattern LIST matches NAME
# (a negated pattern that matches makes the whole list fail, as in sshd).
mb_list_matches() {
    local name=$1 list=$2 pat hit=1
    local -a pats
    IFS=, read -r -a pats <<<"$list"
    for pat in "${pats[@]}"; do
        pat=${pat//\"/}
        case "$pat" in
        '!'*) mb_glob "$name" "${pat#!}" && return 1 ;;
        *) mb_glob "$name" "$pat" && hit=0 ;;
        esac
    done
    return "$hit"
}

# mb_walk FILE DEPTH: reads one sshd configuration file in order, following Include.
# MB_ACTIVE is 1 inside a Match block that could apply to the agent. A block matched by
# Address, Host, LocalAddress, LocalPort or RDomain (or "all") is taken as possibly
# applying: the address a client connects from cannot be known here. User and Group
# criteria are tested against the agent's real name and groups. Blocks after this
# kit's own snippet cannot override it (the first value of a keyword wins) and are not
# examined. State carries over from an included file to the lines after it (the
# stricter reading).
mb_walk() {
    local file=$1 depth=$2 line kw rest crit val groups g could inc f lineno=0 shown
    local -a words
    local badchar='[^A-Za-z0-9_./*?@+:,-]'
    [ "$depth" -le 8 ] || { MB_BAD+=("Include nested deeper than 8 levels at $file"); return 0; }
    [ -f "$file" ] || return 0
    if [ "$file" = "$SSHD_SNIPPET" ]; then MB_OURS=1; MB_ACTIVE=0; return 0; fi
    while IFS= read -r line || [ -n "$line" ]; do
        [ "$MB_OURS" = 0 ] || return 0
        lineno=$((lineno + 1))
        # R364-19: sshd drops trailing whitespace, a carriage return included (a file copied from Windows)
        line=${line%"${line##*[![:space:]]}"}
        line=${line#"${line%%[![:space:]]*}"}
        case "$line" in '#'* | '') continue ;; esac
        shown=${line//[^ -~]/?}
        shown=${shown:0:80}
        # R364-19: sshd strips quotes around a keyword; this reader does not parse quoting, so it refuses
        kw=${line%%[[:space:]=]*}
        if [[ $kw == *\"* ]]; then
            MB_REFUSE+=("$file, line $lineno: a quoted keyword ($shown); write the keyword without quotes so that it can be read")
            continue
        fi
        kw=${kw,,}
        rest=${line#"${line%%[[:space:]=]*}"}
        rest=${rest#"${rest%%[![:space:]=]*}"}
        case "$kw" in
        match)
            MB_ACTIVE=0
            could=1
            read -r -a words <<<"$rest"
            local i=0
            while [ "$i" -lt "${#words[@]}" ]; do
                crit=${words[$i]}
                crit=${crit,,}
                if [ "$crit" = all ]; then i=$((i + 1)); continue; fi
                val=${words[$((i + 1))]:-}
                val=${val//\"/}
                case "$crit" in
                user) mb_list_matches "$AGENT_USER" "$val" || could=0 ;;
                group)
                    groups=$("$P_ID" -Gn "$AGENT_USER" 2>/dev/null || printf '%s' "$AGENT_USER")
                    g=0
                    for f in $groups; do mb_list_matches "$f" "$val" && g=1; done
                    [ "$g" = 1 ] || could=0
                    ;;
                esac
                i=$((i + 2))
            done
            MB_ACTIVE=$could
            ;;
        include)
            if [ "$MB_ACTIVE" = 1 ]; then MB_BAD+=("$file: an Include inside a Match block that could apply to $AGENT_USER (it cannot be analysed)"); fi
            if [[ $rest == *\"* ]]; then
                MB_REFUSE+=("$file, line $lineno: an Include with a quoted path ($shown); write the path without quotes (and without spaces)")
                continue
            fi
            for inc in $rest; do
                if [[ $inc =~ $badchar ]]; then
                    MB_REFUSE+=("$file, line $lineno: an Include pattern with a character this check cannot expand safely ($shown); use only letters, digits and _ . / - + @ , : * ?")
                    continue
                fi
                case "$inc" in /*) ;; *) inc="$SSH_DIR/$inc" ;; esac
                # R364-42: the recorded sshd hash covers sshd_config* and sshd_config.d under /etc/ssh, so an Include
                # may only name files there (no ".." either); anything else would be read by sshd and by nothing here.
                case "$inc" in
                *..*) MB_REFUSE+=("$file, line $lineno: an Include pattern with .. in it ($shown); name the file by its path under $SSH_DIR/sshd_config.d"); continue ;;
                "$SSH_DIR/sshd_config.d/"* | "$SSH_DIR/sshd_config"*) ;;
                *) MB_REFUSE+=("$file, line $lineno: an Include of a file outside $SSH_DIR/sshd_config and $SSH_DIR/sshd_config.d ($shown); the kit hashes only those, so sshd would read a file nothing here watches. Move the settings into $SSH_DIR/sshd_config.d"); continue ;;
                esac
                # Globbing is off in this script (set -f); turn it on only while
                # the Include pattern is expanded into the loop's list, and off
                # again before following each file.
                set +f
                for f in $inc; do
                    set -f
                    # R364-42: a link is refused (the hash would record the link text, not what it points at)
                    if [ -L "$f" ]; then MB_REFUSE+=("$file, line $lineno: $f is a symbolic link; replace it with the file itself"); continue; fi
                    mb_walk "$f" $((depth + 1))
                done
                set -f
            done
            ;;
        *)
            if [ "$MB_ACTIVE" = 1 ]; then
                case "$MB_KEYS" in *" $kw "*) MB_BAD+=("$file: \"${line:0:80}\" (inside a Match block that could apply to $AGENT_USER)") ;; esac
            fi
            ;;
        esac
    done <"$file"
}

# check_sshd_match_blocks: refuses (naming each block) rather than guessing.
# check_program_dirs (round 9): every program saw-ctl runs as root (its P_ constants), saw-bench and saw-ctl must be
# reached only through root-owned directories that are not group- or world-writable, and be root-owned and not
# writable by group or others themselves. If the agent could write the directory holding saw-bench or saw-ctl it
# could replace the program and run its own code through its allowed `saw-ctl restart`. The list is read from the
# saw-ctl being installed, so the two cannot disagree. The same check runs at every close, sweep and maint-status.
chain_component_refuse() { # PATH [-L]
    local c=$1 st own mode
    if [ "${2:-}" = -L ]; then st=$("$P_STAT" -L -c '%u %a %U:%G' -- "$c" 2>/dev/null) || return 0
    else st=$("$P_STAT" -c '%u %a %U:%G' -- "$c" 2>/dev/null) || return 0; fi
    own=${st%% *}
    st=${st#* }
    mode=${st%% *}
    if { [ "$own" != "$ROOT_UID" ] && [ "$own" != 0 ]; } || [[ ! $mode =~ ^[0-7]{3,4}$ ]] || [ $((8#$mode & 8#022)) -ne 0 ]; then
        die "refused: $c is owned by ${st#* } with mode $mode. The kit runs programs from there as root (saw-bench, saw-ctl, the tools saw-ctl calls), and the agent may run saw-ctl restart: anyone who can write that directory or file could replace a program and have it run. Make it root-owned and not writable by group or others (for example: chown root:root and chmod go-w), then run this again"
    fi
}
chain_refuse() { # PATH [-L]
    local p=$1 base="" cur comp
    local -a comps
    case "$p" in "$TRUST_ANCHOR"/*) base=$TRUST_ANCHOR ;; esac
    cur=$base
    IFS=/ read -r -a comps <<<"${p#"$base"}"
    for comp in "${comps[@]}"; do
        [ -n "$comp" ] || continue
        cur="$cur/$comp"
        chain_component_refuse "$cur" "${2:-}"
    done
}
check_program_dirs() {
    local line p r
    [ -f "$HERE/saw-ctl" ] || return 0
    while IFS= read -r line; do
        p=${line#*=}
        [ -e "$p" ] || continue
        chain_refuse "$p" -L
        r=$("$P_READLINK" -f -- "$p" 2>/dev/null) || r=""
        if [ -n "$r" ] && [ "$r" != "$p" ]; then chain_refuse "$r"; fi
    done < <("$P_GREP" -E '^readonly (P_[A-Z0-9_]+|SAW_BENCH_BIN|SAW_CTL_PATH)=/' "$HERE/saw-ctl")
    # the interpreter of saw-ctl and of the units
    if [ -e /bin/bash ]; then
        chain_refuse /bin/bash -L
        r=$("$P_READLINK" -f -- /bin/bash 2>/dev/null) || r=""
        if [ -n "$r" ]; then chain_refuse "$r"; fi
    fi
}

check_sshd_match_blocks() {
    local lnk
    MB_BAD=()
    MB_REFUSE=()
    MB_OURS=0
    MB_ACTIVE=0
    [ -f "$SSHD_CONFIG" ] || die "refused: $SSHD_CONFIG is missing, so its Match blocks cannot be checked"
    # R364-42: a symbolic link among the files the recorded hash covers is refused (the hash would hold only the link text)
    lnk=$("$P_FIND" "$SSH_DIR" \( -name 'sshd_config*' -o -path '*/sshd_config.d/*' \) -type l -print -quit 2>/dev/null || true)
    [ -z "$lnk" ] || die "refused: ${lnk//[^ -~]/?} is a symbolic link; the kit hashes sshd_config and sshd_config.d under $SSH_DIR and would record only the link, not its target. Replace it with the file itself."
    mb_walk "$SSHD_CONFIG" 0
    if [ "${#MB_REFUSE[@]}" -gt 0 ]; then
        die "refused: the sshd configuration cannot be checked safely: ${MB_REFUSE[0]}$([ "${#MB_REFUSE[@]}" -gt 1 ] && printf ' (and %s more)' $((${#MB_REFUSE[@]} - 1)))."
    fi
    if [ "${#MB_BAD[@]}" -gt 0 ]; then
        die "refused: an sshd Match block that could apply to $AGENT_USER (by Address, Host, LocalAddress, LocalPort, User or Group) and comes before this kit's block sets what the kit relies on: ${MB_BAD[0]}$([ "${#MB_BAD[@]}" -gt 1 ] && printf ' (and %s more)' $((${#MB_BAD[@]} - 1))). Remove or narrow it (for example Match User someone-else), then run this again."
    fi
}

check_sshd_effective() {
    local out want k line addr
    # A second line of defence after check_sshd_match_blocks (which reads every Match
    # block and does not depend on any address): sshd's own answer from three
    # sample addresses.
    for addr in 127.0.0.1 192.168.1.10 10.0.0.10; do
        out=$("$P_SSHD" -T -C "user=$AGENT_USER,host=localhost,addr=$addr" 2>&1) || die "sshd -T failed for $AGENT_USER (address $addr): $out"
        for want in 'allowtcpforwarding no' 'allowagentforwarding no' 'allowstreamlocalforwarding no' 'x11forwarding no' \
            'permittunnel no' 'gatewayports no' 'permituserenvironment no' 'permituserrc no' 'passwordauthentication no' \
            'kbdinteractiveauthentication no' 'pubkeyauthentication yes' 'strictmodes yes' 'usepam yes' 'disableforwarding yes' \
            'authenticationmethods publickey' "authorizedkeysfile $KEY_PUB_PATTERN" 'authorizedkeyscommand none' \
            'trustedusercakeys none' 'authorizedprincipalsfile none'; do
            k=0
            while IFS= read -r line; do [ "$line" = "$want" ] && k=1; done <<<"$out"
            [ "$k" = 1 ] || die "sshd -T for $AGENT_USER (address $addr) does not say \"$want\" (is $SSHD_DIR included by $SSHD_CONFIG, and does an earlier Match block override it?)"
        done
    done
}

write_record() {
    local tmp line old="" created=0
    local -A seen=()
    local -a all=()
    tmp=$("$P_MKTEMP" "$MAINT_DIR/record.XXXXXX")
    # Keep the first record's lines: a second run must not forget that the first
    # run created the user.
    if [ -f "$RECORD" ] && [ ! -L "$RECORD" ]; then old=$(<"$RECORD"); fi
    while IFS= read -r line; do
        case "$line" in '#'* | '') continue ;; esac
        [ -z "${seen[$line]:-}" ] || continue
        seen[$line]=1
        all+=("$line")
        [[ $line == "user created "* ]] && created=1
    done < <(printf '%s\n' "$old" "${RECORD_LINES[@]}")
    {
        printf '# installed by setup-agent-access.sh; --remove removes exactly these\n'
        for line in "${all[@]}"; do
            if [ "$created" = 1 ] && [[ $line == "user existing "* ]]; then continue; fi
            printf '%s\n' "$line"
        done
    } >"$tmp"
    "$P_CHMOD" 0600 "$tmp"
    "$P_MV" -T -- "$tmp" "$RECORD"
}

if [ "$REMOVE" = 1 ]; then
    do_remove
else
    do_install
fi
