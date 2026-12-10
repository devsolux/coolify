#!/usr/bin/env bash
# The production checks of a database host that coolify-rs set up (deploy/zenyx-cloud-8/README.md, section 4).
#
# Run it as root on the host, from the repository root of the coolify-rs release that manages the host:
#
#   ssh -o BatchMode=yes root@db.example.com 'bash -s' < deploy/zenyx-cloud-8/verify-host.sh
#
# An argument names the coolify-dbhost version to expect instead of this checkout's:
#
#   ssh -o BatchMode=yes root@db.example.com 'bash -s -- 1.2.0' < deploy/zenyx-cloud-8/verify-host.sh
#
# It changes nothing on the host, reads only settings that are not secret, and prints no secret. Every check runs, so
# one report shows every problem. Exit status: 0 when no check failed (warnings allowed), 1 when one failed, 2 when the
# script could not run. apps/coolify-dbhost/tests/deploy.rs keeps the names below in step with the agent.
set -uo pipefail
export LC_ALL=C

readonly DEFAULT_VERSION=1.2.0

readonly AGENT=/usr/local/lib/coolify-dbhost/coolify-dbhost
readonly HOST_ENV=/etc/coolify-dbhost/host.env
readonly BACKUP_KEY=/etc/coolify-dbhost/backup.key
readonly BACKUP_KEY_SAVED=/etc/coolify-dbhost/backup.key.saved
readonly ENROLLED=/var/lib/coolify-dbhost/enrolled
readonly ENROLLING=/var/lib/coolify-dbhost/enroll-in-progress
readonly RECOVERING=/var/lib/coolify-dbhost/recover-in-progress
readonly BACKUP_LAST_SUCCESS=/var/lib/coolify-dbhost/backup-last-success
readonly WATCHDOG_LAST_RUN=/var/lib/coolify-dbhost/watchdog-last-run
readonly REBOOT_REQUIRED=/var/run/reboot-required
readonly MYSQL_CONTAINER=managed-mysql
readonly POSTGRES_CONTAINER=managed-postgresql
readonly FIREWALL_UNIT=coolify-dbhost-firewall.service
readonly WATCHDOG_TIMER=coolify-dbhost-watchdog.timer
readonly MAINTENANCE_TIMER=coolify-dbhost-maintenance.timer
readonly BACKUP_TIMER=coolify-dbhost-backup.timer
readonly VERIFY_TIMER=coolify-dbhost-backup-verify.timer
# The health checks run every five minutes, and three minutes after a boot.
readonly WATCHDOG_MAX_AGE_SECONDS=900

usage() {
    printf 'usage: verify-host.sh [VERSION]\n  VERSION  the coolify-dbhost version to expect (default %s)\n' \
        "$DEFAULT_VERSION" >&2
}

case ${1:-} in
    -h | --help)
        usage
        exit 0
        ;;
esac
if (($# > 1)); then
    usage
    exit 2
fi
expected=${1:-$DEFAULT_VERSION}
if [[ ! $expected =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    usage
    exit 2
fi
if ((EUID != 0)); then
    printf 'verify-host.sh: run it as root on the database host\n' >&2
    exit 2
fi

failed=0
warned=0
pass() { printf 'PASS  %s\n' "$*"; }
fail() {
    printf 'FAIL  %s\n' "$*"
    failed=$((failed + 1))
}
warn() {
    printf 'WARN  %s\n' "$*"
    warned=$((warned + 1))
}
section() { printf '\n== %s\n' "$*"; }

# check PASS-TEXT FAIL-TEXT COMMAND...: one check, decided by the exit status of COMMAND, whose output is not shown.
check() {
    local ok=$1 bad=$2
    shift 2
    if "$@" >/dev/null 2>&1; then
        pass "$ok"
    else
        fail "$bad"
    fi
}

# has_line TEXT LINE: TEXT holds LINE as a whole line.
has_line() { grep -Fxq -- "$2" <<<"$1"; }

# matches TEXT REGEX: a line of TEXT matches the extended REGEX.
matches() { grep -Eq -- "$2" <<<"$1"; }

# A setting that is not secret: its value in host.env, or its default when the file does not set it. The value is
# unquoted the way the agent reads it. Secret settings are only ever tested for presence (has_setting).
setting() {
    local key=$1 default=$2 line value
    line=$(grep -E "^${key}=" "$HOST_ENV" 2>/dev/null | tail -n 1)
    if [[ -z $line ]]; then
        printf '%s' "$default"
        return
    fi
    value=${line#*=}
    case $value in
        \"*)
            value=${value#\"}
            value=${value%%\"*}
            ;;
        \'*)
            value=${value#\'}
            value=${value%%\'*}
            ;;
        *) value=${value%%[[:space:]]#*} ;;
    esac
    printf '%s' "$value"
}

has_setting() { grep -Eq "^$1=[^[:space:]]" "$HOST_ENV" 2>/dev/null; }

unit_running() {
    local unit=$1
    if [[ $(systemctl is-enabled "$unit" 2>/dev/null) != enabled ]]; then
        fail "$unit is not enabled at boot"
    elif ! systemctl is-active --quiet "$unit"; then
        fail "$unit is not active"
    else
        pass "$unit is enabled and active"
    fi
}

healthy() {
    local container=$1 state
    state=$(docker inspect --format '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' \
        "$container" 2>/dev/null)
    if [[ $state == healthy ]]; then
        pass "$container is healthy"
    else
        fail "$container is ${state:-missing}"
    fi
}

sysctl_is() {
    local name=$1 want=$2 have
    have=$(sysctl -n "$name" 2>/dev/null)
    if [[ $have == "$want" ]]; then
        pass "$name = $want"
    else
        fail "$name is ${have:-unset}, expected $want"
    fi
}

# Seconds since the time in a state file (Unix seconds); nothing when the file is missing or unreadable.
age_of() {
    local at
    at=$(tr -d '[:space:]' <"$1" 2>/dev/null)
    if [[ $at =~ ^[0-9]+$ ]]; then
        printf '%s' $(($(date +%s) - at))
    fi
}

# owned FILE OWNER:MODE: FILE belongs to OWNER with the octal MODE.
owned() { [[ $(stat -c '%U:%a' "$1" 2>/dev/null) == "$2" ]]; }

section 'Agent'
if [[ ! -x $AGENT ]]; then
    fail "the agent is missing: $AGENT"
else
    have=$("$AGENT" version 2>/dev/null)
    want="coolify-dbhost $expected (coolify-dbhost@$expected)"
    if [[ $have == "$want" ]]; then
        pass "$have"
    else
        fail "the agent reports '${have:-nothing}', expected '$want': run Update Agent on the host's Overview"
    fi
fi

section 'Setup'
check 'the database host setup completed' "the setup has not completed ($ENROLLED is missing)" \
    test -f "$ENROLLED"
check 'no setup is unfinished' 'a setup is unfinished: run Set Up again from coolify-rs' \
    test ! -e "$ENROLLING"
check 'no recovery is unfinished' 'a recovery is unfinished: run Recover Database Host again' \
    test ! -e "$RECOVERING"
check "$HOST_ENV belongs to root, mode 0600" "$HOST_ENV is missing, or not root's with mode 0600" \
    owned "$HOST_ENV" root:600

mysql_on=$(setting MANAGED_MYSQL_ENABLED true)
postgres_on=$(setting MANAGED_POSTGRES_ENABLED true)
local_on=$(setting BACKUP_LOCAL_ENABLED false)
s3_on=$(setting BACKUP_S3_ENABLED false)
public_host=$(setting PUBLIC_HOST '')
ssh_sources=$(setting SSH_ALLOWED_CIDRS '')

section 'Production settings'
check "public host: $public_host" 'PUBLIC_HOST is empty' test -n "$public_host"
check "SSH is allowed from: $ssh_sources" 'SSH_ALLOWED_CIDRS is empty: SSH is open to every address' \
    test -n "$ssh_sources"
check 'an alert webhook is set' 'no alert webhook: nobody hears of a failed backup or a stopped database' \
    has_setting ALERT_WEBHOOK_URL
check 'backups go to S3' 'BACKUP_S3_ENABLED is not true: a lost server takes its backups with it' \
    test "$s3_on" = true
if [[ $local_on == true ]]; then
    pass 'backups are also kept on this server'
else
    warn 'BACKUP_LOCAL_ENABLED is not true: every restore reads from S3'
fi
if [[ $s3_on == true && $(setting BACKUP_S3_PREFIX database-backups) == database-backups ]]; then
    warn 'BACKUP_S3_PREFIX is the default: make sure no other host writes to this bucket and prefix'
fi

section 'Services'
unit_running docker.service
unit_running ufw.service
unit_running "$FIREWALL_UNIT"
unit_running "$WATCHDOG_TIMER"
unit_running "$MAINTENANCE_TIMER"
if [[ $local_on == true || $s3_on == true ]]; then
    unit_running "$BACKUP_TIMER"
    unit_running "$VERIFY_TIMER"
fi
unit_running fail2ban.service
unit_running chrony.service
unit_running earlyoom.service
unit_running unattended-upgrades.service
check 'the fail2ban sshd jail runs' 'the fail2ban sshd jail is not running' fail2ban-client status sshd
tracking=$(chronyc -n tracking 2>/dev/null)
check 'the clock is synchronised' 'chrony is not synchronised: TLS, backups and the timers depend on the clock' \
    matches "$tracking" '^Leap status +: Normal$'

section 'Firewall'
ufw_status=$(ufw status verbose 2>/dev/null)
check 'ufw is active' 'ufw is not active' has_line "$ufw_status" 'Status: active'
check 'ufw denies incoming connections by default' 'ufw does not deny incoming connections by default' \
    matches "$ufw_status" '^Default: deny \(incoming\)'
check 'the container port guard (DB-GUARD) is first in DOCKER-USER for every address family' \
    "the container port guard is missing or outdated: $AGENT firewall status" \
    "$AGENT" firewall status
listeners=$(ss -Hltn '( sport = :80 or sport = :443 )' 2>/dev/null)
check 'nothing listens on ports 80 and 443' 'something listens on port 80 or 443: a database host runs no proxy' \
    test -z "$listeners"
containers=$(docker ps --all --format '{{.Names}}' 2>/dev/null)
if has_line "$containers" coolify-proxy; then
    fail 'the coolify-proxy container exists: set the proxy type of the server to None'
else
    pass 'no proxy container'
fi

section 'SSH'
if [[ $(setting SSH_HARDENING auto) == off ]]; then
    warn 'SSH_HARDENING=off: the SSH login methods were left as they were'
else
    sshd_settings=$(sshd -T 2>/dev/null)
    check 'root logs in with a key only' 'root may log in with a password' \
        matches "$sshd_settings" '^permitrootlogin (prohibit-password|without-password)$'
    check 'password logins are off' \
        'password logins are on: add an administrator key and run the server hardening again' \
        has_line "$sshd_settings" 'passwordauthentication no'
    check 'keyboard-interactive logins are off' 'keyboard-interactive logins are on' \
        has_line "$sshd_settings" 'kbdinteractiveauthentication no'
fi

section 'Kernel and memory'
sysctl_is vm.swappiness 1
sysctl_is vm.overcommit_memory 1
if [[ $(setting SWAP_SIZE_MB auto) == 0 ]]; then
    warn 'SWAP_SIZE_MB=0: the server has no swap'
else
    swap_bytes=$(swapon --show=SIZE --noheadings --bytes 2>/dev/null | awk '{s += $1} END {print s + 0}')
    if ((swap_bytes > 0)); then
        pass "swap: $((swap_bytes / 1048576)) MiB"
    else
        fail 'there is no swap'
    fi
fi
if [[ -e $REBOOT_REQUIRED ]]; then
    warn 'security updates wait for a restart: reboot in a quiet hour'
else
    pass 'no restart is waiting'
fi

section 'Databases'
if [[ $mysql_on == true ]]; then
    healthy "$MYSQL_CONTAINER"
fi
if [[ $postgres_on == true ]]; then
    healthy "$POSTGRES_CONTAINER"
fi
paused=$(docker ps --filter status=paused --format '{{.Names}}' 2>/dev/null)
check 'no container is paused' "paused containers: ${paused//$'\n'/ }" test -z "$paused"

section 'Backups'
if [[ $local_on != true && $s3_on != true ]]; then
    fail 'backups are off'
else
    if [[ ! -s $BACKUP_KEY ]]; then
        fail "the backup key is missing: $BACKUP_KEY"
    else
        check 'the backup key belongs to root, mode 0400' 'the backup key must belong to root with mode 0400' \
            owned "$BACKUP_KEY" root:400
    fi
    check 'a copy of the backup key is confirmed (I Have Saved It)' \
        'copy the backup key to a safe place, then choose I Have Saved It on the Backups page' \
        test -f "$BACKUP_KEY_SAVED"
    max_hours=$(setting WATCHDOG_BACKUP_MAX_AGE_HOURS 26)
    age=$(age_of "$BACKUP_LAST_SUCCESS")
    if [[ -z $age ]]; then
        fail 'no backup has completed yet: run Back Up Now'
    elif ((age >= max_hours * 3600)); then
        fail "the newest complete backup is $((age / 3600)) hours old (limit $max_hours)"
    else
        pass "the newest complete backup is $((age / 60)) minutes old"
    fi
fi

section 'Health checks'
age=$(age_of "$WATCHDOG_LAST_RUN")
if [[ -z $age ]]; then
    fail 'the health checks have not run yet: wait five minutes after a boot or a setup'
elif ((age > WATCHDOG_MAX_AGE_SECONDS)); then
    fail "the health checks last ran $((age / 60)) minutes ago"
else
    pass "the health checks ran $((age / 60)) minutes ago"
fi
report=$("$AGENT" watchdog status 2>/dev/null)
if [[ $report == 'open problems: 0' ]]; then
    pass 'the health checks report no open problem'
elif [[ $report == 'open problems: '* ]]; then
    count=${report#open problems: }
    fail "open problems of the health checks: ${count%%$'\n'*} (the Overview lists them)"
    printf '%s\n' "$report" | tail -n +2 | sed 's/^/        /'
else
    fail "the health checks gave no report: $AGENT watchdog status"
fi

printf '\n'
if ((failed > 0)); then
    printf 'NOT READY: %d checks failed, %d warnings.\n' "$failed" "$warned"
    exit 1
fi
printf 'READY: every host check passed, with %d warnings. Go on with the runbook checks from coolify-rs and the application servers.\n' \
    "$warned"
