#!/bin/bash
## Replaces the running coolify-rs containers. Derived from Coolify's scripts/upgrade.sh (Apache-2.0).
## The database is dumped first, and the upgrade stops when that fails.

LATEST_IMAGE=${1:-latest}
LATEST_HELPER_VERSION=${2:-latest}
ENV_FILE="/data/coolify/source/.env"
if [ -n "${3+x}" ]; then
    REGISTRY_URL="$3"
elif [ -f "$ENV_FILE" ] && grep -q "^REGISTRY_URL=" "$ENV_FILE"; then
    REGISTRY_URL=$(grep "^REGISTRY_URL=" "$ENV_FILE" | cut -d '=' -f2- | head -n1)
else
    REGISTRY_URL="docker.io"
fi
SKIP_BACKUP=${4:-false}
# The folder of the release's files and the SHA-256 of its SHA256SUMS. Coolify passes both (ADR 0020): the release it
# resolved and checked, so every file below comes from that release, never from an address that moves to a newer one.
ASSET_BASE=${5:-}
SUMS_SHA256=${6:-}
STATUS_FILE="/data/coolify/source/.upgrade-status"
STATUS_LOCK_FILE="/data/coolify/source/.upgrade-status.lock"
BACKUP_DIR="/data/coolify/backups/coolify-rs-upgrades"
BACKUPS_KEPT=10

# Reads one value of .env.
existing_setting() {
    grep "^$1=" "$ENV_FILE" 2>/dev/null | head -n1 | cut -d '=' -f2- || true
}
CDN="${COOLIFY_RS_CDN:-$(existing_setting COOLIFY_RS_CDN)}"
GITHUB_RELEASES="https://github.com/devsolux/coolify/releases"
CDN="${CDN:-${GITHUB_RELEASES}/latest/download}"
CDN="${CDN%/}"
if [ -n "$ASSET_BASE" ]; then
    CDN="${ASSET_BASE%/}"
elif [ "$CDN" = "${GITHUB_RELEASES}/latest/download" ] && [[ "$LATEST_IMAGE" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    # Run by hand for a version: the files of that release, not of whatever release is the latest by then.
    CDN="${GITHUB_RELEASES}/download/v${LATEST_IMAGE}"
fi
COOLIFY_RS_REGISTRY="${COOLIFY_RS_REGISTRY:-$(existing_setting COOLIFY_RS_REGISTRY)}"
COOLIFY_RS_REGISTRY="${COOLIFY_RS_REGISTRY:-ghcr.io}"
COOLIFY_RS_IMAGE="${COOLIFY_RS_IMAGE:-$(existing_setting COOLIFY_RS_IMAGE)}"
COOLIFY_RS_IMAGE="${COOLIFY_RS_IMAGE:-devsolux/coolify-rs}"
COOLIFY_RS_PULL="${COOLIFY_RS_PULL:-$(existing_setting COOLIFY_RS_PULL)}"
COOLIFY_RS_PULL="${COOLIFY_RS_PULL:-true}"

DATE=$(date +%Y-%m-%d-%H-%M-%S)
LOGFILE="/data/coolify/source/upgrade-${DATE}.log"

# Helper function to log with timestamp
log() {
    echo "[$(date '+%Y-%m-%d %H:%M:%S')] $1" >>"$LOGFILE"
}

# Helper function to log section headers
log_section() {
    echo "" >>"$LOGFILE"
    echo "============================================================" >>"$LOGFILE"
    echo "[$(date '+%Y-%m-%d %H:%M:%S')] $1" >>"$LOGFILE"
    echo "============================================================" >>"$LOGFILE"
}

# Helper function to write upgrade status for API polling
# Holds the lock that coolify-rs takes when it writes an error before an upgrade starts, so neither write is lost.
write_status() {
    local line="${1}|${2}|$(date -Iseconds)"
    if command -v flock >/dev/null 2>&1; then
        (
            flock -w 10 9 || true
            echo "$line" > "$STATUS_FILE"
        ) 9>"$STATUS_LOCK_FILE"
    else
        echo "$line" > "$STATUS_FILE"
    fi
}

# Dumps the database of the installation. Returns non-zero when no complete dump was written.
# A stopped coolify-db container is started for the dump; the restart below replaces it anyway. Only a server
# without the coolify-db volume has no database to back up. COOLIFY_RS_SKIP_DB_BACKUP=true upgrades without one.
backup_database() {
    local db_user db_name target waited=0
    db_user=$(existing_setting DB_USERNAME)
    db_name=$(existing_setting DB_DATABASE)
    if [ "${COOLIFY_RS_SKIP_DB_BACKUP:-false}" = "true" ]; then
        log "WARNING: COOLIFY_RS_SKIP_DB_BACKUP=true, so the database is not backed up"
        return 0
    fi
    if ! docker ps --format '{{.Names}}' | grep -qx coolify-db; then
        if docker ps -a --format '{{.Names}}' | grep -qx coolify-db; then
            log "Starting the stopped coolify-db container to back up the database"
            docker start coolify-db >>"$LOGFILE" 2>&1 || return 1
            until docker exec coolify-db pg_isready -U "${db_user:-coolify}" -d "${db_name:-coolify}" >/dev/null 2>&1; do
                if [ "$waited" -ge 60 ]; then
                    log "ERROR: coolify-db did not accept connections within 60 seconds"
                    return 1
                fi
                sleep 2
                waited=$((waited + 2))
            done
        elif docker volume inspect coolify-db >/dev/null 2>&1; then
            log "ERROR: The coolify-db volume exists, but there is no coolify-db container to dump it with"
            return 1
        else
            log "No coolify-db volume, so there is no database to back up"
            return 0
        fi
    fi
    target="${BACKUP_DIR}/pre-upgrade-${DATE}.dump"
    mkdir -p "$BACKUP_DIR"
    if ! docker exec coolify-db pg_dump -U "${db_user:-coolify}" -d "${db_name:-coolify}" -Fc >"${target}.partial" 2>>"$LOGFILE"; then
        rm -f "${target}.partial"
        return 1
    fi
    mv "${target}.partial" "$target"
    chown -R 9999:root "$BACKUP_DIR"
    chmod 700 "$BACKUP_DIR"
    chmod 600 "$target"
    log "Database backup written to ${target}"
    # Oldest first; the newest ones stay.
    ls -1 "$BACKUP_DIR"/pre-upgrade-*.dump 2>/dev/null | sort | head -n "-${BACKUPS_KEPT}" | while read -r old; do
        rm -f "$old"
    done
}

# Print the first gateway of a network that Docker reports with a prefix length (fd00::1/64).
# Docker Engine 27.0 to 28.0.0 does this for IPv6 until the daemon restarts (https://github.com/moby/moby/pull/49520).
# The Docker CLI and Compose in the helper image fail on such a network with a ParseAddr error.
network_gateway_with_prefix() {
    docker network inspect "$1" --format '{{range .IPAM.Config}}{{.Gateway}} {{end}}' 2>&1 | grep -oE '[0-9A-Fa-f:.]+/[0-9]+' | head -n1
}

# Make sure the coolify network exists and the helper image can read it.
# It is created when starting coolify-rs with docker compose
ensure_coolify_network() {
    log "Checking Docker network 'coolify'..."
    if ! docker network inspect coolify >/dev/null 2>&1; then
        log "Network 'coolify' does not exist, creating..."
        if ! docker network create --attachable --ipv6 coolify 2>/dev/null; then
            log "Failed to create network with IPv6, trying without IPv6..."
            docker network create --attachable coolify 2>/dev/null
            log "Network 'coolify' created without IPv6"
        elif [ -n "$(network_gateway_with_prefix coolify)" ]; then
            # No container uses the new network yet, so it is safe to recreate it.
            log "Docker reports the IPv6 gateway of network 'coolify' with a prefix length, recreating it without IPv6..."
            docker network rm coolify >/dev/null 2>&1
            docker network create --attachable coolify 2>/dev/null
            log "Network 'coolify' created without IPv6"
        else
            log "Network 'coolify' created with IPv6 support"
        fi
        return 0
    fi

    log "Network 'coolify' already exists"
    local gateway
    gateway=$(network_gateway_with_prefix coolify)
    if [ -n "$gateway" ]; then
        local message="Docker Engine $(docker version --format '{{.Server.Version}}' 2>/dev/null) reports the gateway of the 'coolify' network as ${gateway}, which Coolify cannot read (Docker Engine bug, fixed in 28.0.1). Run 'systemctl restart docker' (this restarts all containers) or upgrade Docker Engine, then upgrade Coolify again."
        log "ERROR: ${message}"
        write_status "error" "$message"
        echo "     ERROR: ${message}"
        return 1
    fi
}

# Pull an image. Retry with backoff, because the registry can rate limit many instances that pull at the same time.
pull_image() {
    local image="$1"
    local attempt=1
    local max_attempts=5
    local delay=15
    until docker pull "$image" >>"$LOGFILE" 2>&1; do
        if [ "$attempt" -ge "$max_attempts" ]; then
            return 1
        fi
        log "Pull of $image failed (attempt $attempt/$max_attempts). Retrying in ${delay}s..."
        echo "     Pull failed (attempt $attempt/$max_attempts). Retrying in ${delay}s..."
        sleep "$((delay + RANDOM % 10))"
        attempt=$((attempt + 1))
        delay=$((delay * 2))
    done
}

echo ""
echo "=========================================="
echo "   coolify-rs Upgrade - ${DATE}"
echo "=========================================="
echo ""

# Initialize log file with header
echo "============================================================" >>"$LOGFILE"
echo "coolify-rs Upgrade Log" >>"$LOGFILE"
echo "Started: $(date '+%Y-%m-%d %H:%M:%S')" >>"$LOGFILE"
echo "Target Version: ${LATEST_IMAGE}" >>"$LOGFILE"
echo "Helper Version: ${LATEST_HELPER_VERSION}" >>"$LOGFILE"
echo "Registry URL: ${REGISTRY_URL}" >>"$LOGFILE"
echo "============================================================" >>"$LOGFILE"

log_section "Step 1/6: Downloading configuration files"
write_status "1" "Downloading configuration files"
echo "1/6 Downloading latest configuration files..."
# The files go into place only after the database backup, so a failed download or backup leaves the installation as it was.
if ! DOWNLOAD_DIR=$(mktemp -d /data/coolify/source/.upgrade-download.XXXXXX); then
    log "ERROR: Could not create a directory for the downloads in /data/coolify/source"
    write_status "error" "Could not create a directory for the downloads in /data/coolify/source"
    echo "     ERROR: Could not create a directory for the downloads in /data/coolify/source. Aborting upgrade."
    exit 1
fi
trap 'rm -rf "$DOWNLOAD_DIR"' EXIT

# Stops the upgrade before anything changed: $1 is the message.
abort_download() {
    log "ERROR: $1"
    write_status "error" "$1"
    echo "     ERROR: $1. Aborting upgrade."
    exit 1
}

# Downloads ${CDN}/$1 to the download directory as $2. Stops the upgrade when the download fails.
download() {
    log "Downloading $1 from ${CDN}/$1"
    if ! curl -fsSL --proto '=https,http' "${CDN}/$1" -o "${DOWNLOAD_DIR}/$2" 2>>"$LOGFILE"; then
        log "ERROR: Failed to download ${CDN}/$1"
        abort_download "Failed to download $1 from ${CDN}"
    fi
}

# Downloads ${CDN}/$1 as $2 and checks it against the release's SHA256SUMS.
download_checked() {
    local expected
    download "$1" "$2"
    expected=$(awk -v name="$1" '$2 == name || $2 == "*" name { print $1; exit }' "${DOWNLOAD_DIR}/SHA256SUMS")
    if [ -z "$expected" ]; then
        abort_download "The SHA256SUMS of the release does not list $1"
    fi
    if ! echo "${expected}  ${DOWNLOAD_DIR}/$2" | sha256sum -c --status 2>>"$LOGFILE"; then
        abort_download "$1 does not match the SHA256SUMS of the release"
    fi
}

download SHA256SUMS SHA256SUMS
if [ -n "$SUMS_SHA256" ] && ! echo "${SUMS_SHA256}  ${DOWNLOAD_DIR}/SHA256SUMS" | sha256sum -c --status 2>>"$LOGFILE"; then
    abort_download "The SHA256SUMS at ${CDN} is not the one Coolify checked"
fi
download_checked docker-compose.yml docker-compose.yml
download_checked docker-compose.prod.yml docker-compose.prod.yml
download_checked env.production .env.production
download_checked upgrade-postgres.sh upgrade-postgres.sh
chmod +x "${DOWNLOAD_DIR}/upgrade-postgres.sh"
log "Configuration files downloaded and checked against SHA256SUMS"
echo "     Done."

# Extract all images from the downloaded docker-compose configuration
log "Extracting all images from docker-compose configuration..."
COMPOSE_FILES="-f ${DOWNLOAD_DIR}/docker-compose.yml -f ${DOWNLOAD_DIR}/docker-compose.prod.yml"

# Check if custom compose file exists
if [ -f /data/coolify/source/docker-compose.custom.yml ]; then
    COMPOSE_FILES="$COMPOSE_FILES -f /data/coolify/source/docker-compose.custom.yml"
    log "Including custom docker-compose.yml in image extraction"
fi

# Check if PostgreSQL upgrade override exists
if [ -f /data/coolify/source/docker-compose.postgres-upgrade.yml ]; then
    COMPOSE_FILES="$COMPOSE_FILES -f /data/coolify/source/docker-compose.postgres-upgrade.yml"
    log "Including PostgreSQL upgrade compose override in image extraction"
fi

# Get all unique images from docker compose config
# LATEST_IMAGE env var is needed for image substitution in compose files
IMAGES=$(REGISTRY_URL=${REGISTRY_URL} COOLIFY_RS_REGISTRY=${COOLIFY_RS_REGISTRY} COOLIFY_RS_IMAGE=${COOLIFY_RS_IMAGE} LATEST_IMAGE=${LATEST_IMAGE} docker compose --project-directory /data/coolify/source --env-file "$ENV_FILE" $COMPOSE_FILES config --images 2>/dev/null | sort -u)

if [ -z "$IMAGES" ]; then
    log "ERROR: Failed to extract images from docker-compose files"
    write_status "error" "Failed to parse docker-compose configuration"
    echo "     ERROR: Failed to parse docker-compose configuration. Aborting upgrade."
    exit 1
fi

log "Images to pull:"
echo "$IMAGES" | while read img; do log "  - $img"; done

# An image built or loaded on this server must be here before anything changes.
COOLIFY_RS_IMAGE_REF="${COOLIFY_RS_REGISTRY}/${COOLIFY_RS_IMAGE}:${LATEST_IMAGE}"
if [ "$COOLIFY_RS_PULL" = "false" ] && ! docker image inspect "$COOLIFY_RS_IMAGE_REF" >/dev/null 2>&1; then
    log "ERROR: $COOLIFY_RS_IMAGE_REF is not on this server and COOLIFY_RS_PULL=false"
    write_status "error" "$COOLIFY_RS_IMAGE_REF is not on this server, and this installation does not pull images (COOLIFY_RS_PULL=false). Load it first."
    echo "     ERROR: $COOLIFY_RS_IMAGE_REF is not on this server. Aborting upgrade."
    exit 1
fi

log_section "Backing up the database"
echo "     Backing up the database..."
if ! backup_database; then
    log "ERROR: The database backup failed"
    write_status "error" "The database backup failed, so the upgrade was not started."
    echo "     ERROR: The database backup failed. Aborting upgrade."
    exit 1
fi

for file in docker-compose.yml docker-compose.prod.yml .env.production upgrade-postgres.sh; do
    mv -f "${DOWNLOAD_DIR}/${file}" "/data/coolify/source/${file}"
done
log "Configuration files moved into /data/coolify/source"

# Backup existing .env file before making any changes
if [ "$SKIP_BACKUP" != "true" ]; then
    if [ -f "$ENV_FILE" ]; then
        echo "     Creating backup of .env file..."
        log "Creating backup of .env file to .env-$DATE"
        cp "$ENV_FILE" "$ENV_FILE-$DATE"
        log "Backup created: ${ENV_FILE}-${DATE}"
    else
        log "WARNING: No existing .env file found to backup"
    fi
fi

log_section "Step 2/6: Updating environment configuration"
write_status "2" "Updating environment configuration"
echo ""
echo "2/6 Updating environment configuration..."
log "Merging .env.production values into .env"
awk -F '=' '!seen[$1]++' "$ENV_FILE" /data/coolify/source/.env.production > "$ENV_FILE.tmp" && mv "$ENV_FILE.tmp" "$ENV_FILE"
log "Environment file merged successfully"

update_env_var() {
    local key="$1"
    local value="$2"

    # If variable "key=" exists but has no value, update the value of the existing line
    if grep -q "^${key}=$" "$ENV_FILE"; then
        sed -i "s|^${key}=$|${key}=${value}|" "$ENV_FILE"
        log "Updated ${key} (was empty)"
    # If variable "key=" doesn't exist, append it to the file with value
    elif ! grep -q "^${key}=" "$ENV_FILE"; then
        printf '%s=%s\n' "$key" "$value" >>"$ENV_FILE"
        log "Added ${key} (was missing)"
    fi
}

set_env_var() {
    local key="$1"
    local value="$2"

    if grep -q "^${key}=" "$ENV_FILE"; then
        sed -i "s|^${key}=.*|${key}=${value}|" "$ENV_FILE"
        log "Updated ${key}"
    else
        printf '%s=%s\n' "$key" "$value" >>"$ENV_FILE"
        log "Added ${key}"
    fi
}

log "Checking environment variables..."
set_env_var "REGISTRY_URL" "$REGISTRY_URL"
set_env_var "COOLIFY_RS_REGISTRY" "$COOLIFY_RS_REGISTRY"
set_env_var "COOLIFY_RS_IMAGE" "$COOLIFY_RS_IMAGE"
update_env_var "PUSHER_APP_ID" "$(openssl rand -hex 32)"
update_env_var "PUSHER_APP_KEY" "$(openssl rand -hex 32)"
update_env_var "PUSHER_APP_SECRET" "$(openssl rand -hex 32)"
update_env_var "PUSHER_BACKEND_PORT" "6001"
log "Environment variables check complete"
echo "     Done."

ensure_coolify_network || exit 1

# coolify-rs takes the client address from X-Forwarded-For only from trusted proxies (ADR 0006).
# Coolify's proxy reaches it over the coolify network, so that network is trusted; without it every
# visitor shares the proxy's address and per-address limits apply to everyone at once. Only set
# when missing, so an operator's own value stays.
coolify_subnets=$(docker network inspect coolify --format '{{range .IPAM.Config}}{{.Subnet}} {{end}}' 2>/dev/null |
    tr ' ' '\n' | grep -E '^([0-9]{1,3}\.){3}[0-9]{1,3}/[0-9]{1,2}$|^[0-9A-Fa-f:]+/[0-9]{1,3}$' | paste -sd, -)
if [ -n "$coolify_subnets" ]; then
    update_env_var "COOLIFY_RS_TRUSTED_PROXIES" "$coolify_subnets"
fi

mkdir -p /data/coolify/images/{avatars,project-icons}
chown -R 9999:root /data/coolify/images
chmod -R 700 /data/coolify/images

# Fix SSH directory ownership if not owned by container user UID 9999 (fixes #6621)
# Only changes owner — preserves existing group to respect custom setups
SSH_OWNER=$(stat -c '%u' /data/coolify/ssh 2>/dev/null || echo "unknown")
if [ "$SSH_OWNER" != "9999" ]; then
    log "Fixing SSH directory ownership (was owned by UID $SSH_OWNER)"
    chown -R 9999 /data/coolify/ssh
    chmod -R 700 /data/coolify/ssh
fi

# Check if Docker config file exists
DOCKER_CONFIG_MOUNT=""
if [ -f /root/.docker/config.json ]; then
    DOCKER_CONFIG_MOUNT="-v /root/.docker/config.json:/root/.docker/config.json"
    log "Docker config mount enabled: /root/.docker/config.json"
fi

log_section "Step 3/6: Pulling Docker images"
write_status "3" "Pulling Docker images"
echo ""
echo "3/6 Pulling Docker images..."
echo "     This may take a few minutes depending on your connection."

# Also pull the helper image (not in compose files but needed for upgrade)
HELPER_IMAGE="${REGISTRY_URL:-docker.io}/coollabsio/coolify-helper:${LATEST_HELPER_VERSION}"
echo "     - Pulling $HELPER_IMAGE..."
log "Pulling image: $HELPER_IMAGE"
if pull_image "$HELPER_IMAGE"; then
    log "Successfully pulled $HELPER_IMAGE"
else
    log "ERROR: Failed to pull $HELPER_IMAGE"
    write_status "error" "Failed to pull $HELPER_IMAGE"
    echo "     ERROR: Failed to pull $HELPER_IMAGE. Aborting upgrade."
    exit 1
fi

# Pull all images from compose config
# Using a for loop to avoid subshell issues with exit
for IMAGE in $IMAGES; do
    if [ "$IMAGE" = "$COOLIFY_RS_IMAGE_REF" ] && [ "$COOLIFY_RS_PULL" = "false" ]; then
        if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
            log "ERROR: $IMAGE is not on this server and COOLIFY_RS_PULL=false"
            write_status "error" "$IMAGE is not on this server"
            echo "     ERROR: $IMAGE is not on this server. Aborting upgrade."
            exit 1
        fi
        log "Using the local image: $IMAGE"
        continue
    fi
    if [ -n "$IMAGE" ]; then
        echo "     - Pulling $IMAGE..."
        log "Pulling image: $IMAGE"
        if pull_image "$IMAGE"; then
            log "Successfully pulled $IMAGE"
        else
            log "ERROR: Failed to pull $IMAGE"
            write_status "error" "Failed to pull $IMAGE"
            echo "     ERROR: Failed to pull $IMAGE. Aborting upgrade."
            exit 1
        fi
    fi
done

log "All images pulled successfully"
echo "     All images pulled successfully."

set_env_var "LATEST_IMAGE" "$LATEST_IMAGE"
set_env_var "COOLIFY_VERSION" "$LATEST_IMAGE"

log_section "Step 4/6: Stopping and restarting containers"
write_status "4" "Stopping containers"
echo ""
echo "4/6 Stopping containers and starting new ones..."
echo "     This step will restart all coolify-rs containers."
echo "     Check the log file for details: ${LOGFILE}"

# From this point forward, we need to ensure the script continues even if
# the SSH connection is lost (which happens when coolify container stops)
# We use a subshell with nohup to ensure completion
log "Starting container restart sequence (detached)..."

nohup bash -c "
    LOGFILE='$LOGFILE'
    STATUS_FILE='$STATUS_FILE'
    DOCKER_CONFIG_MOUNT='$DOCKER_CONFIG_MOUNT'
    REGISTRY_URL='$REGISTRY_URL'
    LATEST_HELPER_VERSION='$LATEST_HELPER_VERSION'
    LATEST_IMAGE='$LATEST_IMAGE'

    log() {
        echo \"[\$(date '+%Y-%m-%d %H:%M:%S')] \$1\" >>\"\$LOGFILE\"
    }

    write_status() {
        echo \"\$1|\$2|\$(date -Iseconds)\" > \"\$STATUS_FILE\"
    }

    # Stop and remove containers
    for container in coolify coolify-db coolify-redis; do
        if docker ps -a --format '{{.Names}}' | grep -q \"^\${container}\$\"; then
            log \"Stopping container: \${container}\"
            docker stop \"\$container\" >>\"\$LOGFILE\" 2>&1 || true
            log \"Removing container: \${container}\"
            docker rm \"\$container\" >>\"\$LOGFILE\" 2>&1 || true
            log \"Container \${container} stopped and removed\"
        else
            log \"Container \${container} not found (skipping)\"
        fi
    done
    log \"Container cleanup complete\"

    # Start new containers
    echo '' >>\"\$LOGFILE\"
    echo '============================================================' >>\"\$LOGFILE\"
    log 'Step 5/6: Starting new containers'
    echo '============================================================' >>\"\$LOGFILE\"
    write_status '5' 'Starting new containers'

    COMPOSE_FILES='-f /data/coolify/source/docker-compose.yml -f /data/coolify/source/docker-compose.prod.yml'
    if [ -f /data/coolify/source/docker-compose.custom.yml ]; then
        log 'Using custom docker-compose.yml'
        COMPOSE_FILES=\"\$COMPOSE_FILES -f /data/coolify/source/docker-compose.custom.yml\"
    fi
    if [ -f /data/coolify/source/docker-compose.postgres-upgrade.yml ]; then
        log 'Using PostgreSQL upgrade compose override'
        COMPOSE_FILES=\"\$COMPOSE_FILES -f /data/coolify/source/docker-compose.postgres-upgrade.yml\"
    fi

    log 'Running docker compose up...'
    if docker run -v /data/coolify/source:/data/coolify/source -v /var/run/docker.sock:/var/run/docker.sock \${DOCKER_CONFIG_MOUNT} --rm \${REGISTRY_URL:-docker.io}/coollabsio/coolify-helper:\${LATEST_HELPER_VERSION} bash -c \"LATEST_IMAGE=\${LATEST_IMAGE} docker compose --env-file /data/coolify/source/.env \${COMPOSE_FILES} up -d --remove-orphans --wait --wait-timeout 60\" >>\"\$LOGFILE\" 2>&1; then
        log 'Docker compose up completed'
    elif [ \"\$(docker inspect --format '{{.State.Running}}' coolify 2>/dev/null)\" = 'true' ]; then
        # A slow first start (for example long migrations) can pass the wait timeout. coolify-rs is still starting.
        log 'Docker compose up did not finish waiting, but the coolify container is running'
    else
        log 'ERROR: Docker compose up failed and the coolify container is not running'
        write_status 'error' \"Coolify did not start. Check the upgrade log: \$LOGFILE\"
        exit 1
    fi

    # Final log entry
    echo '' >>\"\$LOGFILE\"
    echo '============================================================' >>\"\$LOGFILE\"
    log 'Step 6/6: Upgrade complete'
    echo '============================================================' >>\"\$LOGFILE\"
    write_status '6' 'Upgrade complete'
    log 'coolify-rs upgrade completed successfully'
    log \"Version: \${LATEST_IMAGE}\"
    echo '' >>\"\$LOGFILE\"
    echo '============================================================' >>\"\$LOGFILE\"
    echo \"Upgrade completed: \$(date '+%Y-%m-%d %H:%M:%S')\" >>\"\$LOGFILE\"
    echo '============================================================' >>\"\$LOGFILE\"

    # Clean up status file after a short delay to allow frontend to read completion
    sleep 10
    rm -f \"\$STATUS_FILE\"
    log 'Status file cleaned up'
" >>"$LOGFILE" 2>&1 &

# Give the background process a moment to start
sleep 2
log "Container restart sequence started in background (PID: $!)"
echo ""
echo "5/6 Containers are being restarted in the background..."
echo "6/6 Upgrade process initiated!"
echo ""
echo "=========================================="
echo "   coolify-rs upgrade to ${LATEST_IMAGE} in progress"
echo "=========================================="
echo ""
echo "   The upgrade will continue in the background."
echo "   coolify-rs will be available again shortly."
echo "   Log file: ${LOGFILE}"
