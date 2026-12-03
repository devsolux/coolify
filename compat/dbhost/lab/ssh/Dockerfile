# The SSH lab of database hosts (compat/dbhost/lab/ssh, started by scripts/dbhost-lab-up.sh): an Ubuntu 24.04 server
# that coolify-rs reaches over SSH as root and sets up from scratch, as it would a real one. Docker runs inside it.
#
# The packages the server hardening installs are here already, so it finds them; everything else the setup does, it
# does. No systemd runs in a container, so PID 1 is a script named systemd (the server check reads /proc/1/comm), and
# bin/ holds stand-ins for the programs that need systemd or change the Docker VM's kernel. See README.md.
FROM ubuntu:24.04

ARG TEST_PUBLIC_KEY
ENV DEBIAN_FRONTEND=noninteractive

# The hardening's packages (coolify_dbhost_agent::harden::PACKAGES and DOCKER_PACKAGES), Docker from Docker's own
# repository as the hardening adds it, and sshd.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl gnupg openssh-server \
      git jq htop ncdu fail2ban ufw unattended-upgrades chrony openssl iptables iproute2 rsync logrotate python3 \
      earlyoom bash-completion procps util-linux kmod gawk sed grep coreutils findutils \
 && install -m 0755 -d /etc/apt/keyrings \
 && curl -fsSL --retry 5 https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc \
 && echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" \
      > /etc/apt/sources.list.d/docker.list \
 && apt-get update \
 && apt-get install -y --no-install-recommends docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin \
 && rm -rf /var/lib/apt/lists/*

COPY bin/ /usr/local/bin/
COPY systemd dockerd-restart /usr/local/lib/lab/

RUN set -eu; chmod 0755 /usr/local/bin/* /usr/local/lib/lab/*; \
    mkdir -p /root/.ssh /run/sshd /run/lab-units; \
    echo "$TEST_PUBLIC_KEY" > /root/.ssh/authorized_keys; \
    chmod 700 /root/.ssh; chmod 600 /root/.ssh/authorized_keys; \
    printf 'PermitRootLogin prohibit-password\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n' \
      > /etc/ssh/sshd_config.d/00-lab.conf; \
    ssh-keygen -A

EXPOSE 22
ENTRYPOINT ["/usr/local/lib/lab/systemd"]
