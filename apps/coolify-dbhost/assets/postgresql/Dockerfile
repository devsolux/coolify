# Managed PostgreSQL of coolify-dbhost: the official image plus pgBackRest (physical backups, WAL archive and
# point-in-time recovery) and pgvector. Built on the server, never pushed: tag coolify-dbhost/postgresql:VERSION.
# The agent rebuilds it when this file or the base image changes.
ARG POSTGRES_VERSION=18
FROM postgres:${POSTGRES_VERSION}

# The official image already carries the PGDG apt source, so pgBackRest and the extension match the server version.
# The packaged /etc/pgbackrest.conf is removed: pgBackRest falls back to it when /etc/pgbackrest/pgbackrest.conf is
# missing, and a backup must never run with a configuration that the agent did not write.
# hadolint ignore=DL3008
RUN set -eux; \
  apt-get update; \
  apt-get install -y --no-install-recommends pgbackrest "postgresql-${PG_MAJOR}-pgvector"; \
  rm -rf /var/lib/apt/lists/* /etc/pgbackrest.conf; \
  install -d -m 0755 /etc/pgbackrest; \
  install -d -m 0750 -o postgres -g postgres /var/lib/pgbackrest /var/log/pgbackrest /var/spool/pgbackrest; \
  pgbackrest version

LABEL coolify-dbhost.managed=true
