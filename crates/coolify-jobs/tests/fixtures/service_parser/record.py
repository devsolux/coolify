#!/usr/bin/env python3
"""Records the expected results of tests/service_parser.rs on the reference instance.

    python3 record.py           records every case
    python3 record.py NAME...   records only the named cases, leaving the other files as they are
"""
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
CONTAINER = "coolify-rs-reference-coolify-1"
REFERENCE = "/var/www/html/tests/Fixtures/parser/service-reference.yaml"
UPSTREAM = os.path.join(HERE, "../../../../../.upstream/snapshot/tests/Fixtures/parser/service-reference.yaml")
# The team, server, server settings and destination every case runs on, as the first recordings
# found them. A fresh reference instance has none of them: the harness inserts the missing ones in
# its rolled-back transaction.
BOOTSTRAP_FROM = os.path.join(HERE, "expected", "uptime-kuma.json")
BOOTSTRAP_ROWS = ("team", "server", "server_settings", "standalone_docker")

DOMAINS = [{"name": "uptime-kuma", "url": "https://kuma.example.test:3001"}, "parse"]

# Every CPU, memory and process limit Docker Compose takes for a container, as a top-level key, under
# `deploy.resources`, and as integer, float and string scalars, on applications and a database.
RESOURCE_LIMITS = """services:
  web:
    image: nginx:1.27
    environment:
      - SERVICE_URL_WEB_80
    mem_limit: 512m
    memswap_limit: 512m
    mem_reservation: 256m
    mem_swappiness: 0
    cpus: 0.5
    cpu_shares: 512
    cpuset: '0,1'
    pids_limit: 256
    oom_score_adj: 500
    ulimits:
      nproc: 65535
      nofile:
        soft: 20000
        hard: 40000
  worker:
    image: busybox:1.36
    command: sleep infinity
    deploy:
      resources:
        limits:
          cpus: '0.75'
          memory: 768M
          pids: 128
        reservations:
          cpus: '0.25'
          memory: 128M
  db:
    image: postgres:16-alpine
    environment:
      - POSTGRES_PASSWORD=${SERVICE_PASSWORD_POSTGRES}
    shm_size: 256m
    mem_limit: 2147483648
    cpus: 2
"""

CASES = [
    {"name": "uptime-kuma", "template": "uptime-kuma", "steps": ["parse", "parse", *DOMAINS]},
    {"name": "wordpress-with-mariadb", "template": "wordpress-with-mariadb"},
    {"name": "minio", "template": "budibase"},
    {"name": "logto", "template": "logto"},
    {"name": "garage", "template": "garage"},
    {"name": "pocketbase", "template": "pocketbase"},
    {"name": "appwrite", "template": "appwrite"},
    {"name": "supabase", "template": "supabase"},
    {"name": "reference", "compose_file": "/tmp/service-reference.yaml"},
    {"name": "reference-escape-off", "compose_file": "/tmp/service-reference.yaml", "service": {"is_container_label_escape_enabled": False}},
    {"name": "reference-exact-traefik", "compose_file": "/tmp/service-reference.yaml", "server_settings": {"generate_exact_labels": True}, "proxy_type": "TRAEFIK"},
    {"name": "reference-exact-caddy", "compose_file": "/tmp/service-reference.yaml", "server_settings": {"generate_exact_labels": True}, "proxy_type": "CADDY"},
    {"name": "invalid-yaml", "compose": "services:\n  a: [\n"},
    {"name": "unsafe-name", "compose": "services:\n  'a;b':\n    image: nginx\n"},
    {"name": "resource-limits", "compose": RESOURCE_LIMITS},
    {"name": "openwa-with-postgresql-and-redis", "template": "openwa-with-postgresql-and-redis"},
    {"name": "comments", "compose": "services:\n  web:\n    image: nginx\n    environment:\n      - A=${A:-x} # first comment\n      - B=${B} # second\n      - SERVICE_URL_WEB_80=/api # path\n"},
]


def main():
    only = set(sys.argv[1:])
    unknown = only - {case["name"] for case in CASES}
    if unknown:
        sys.exit("unknown cases: " + ", ".join(sorted(unknown)))
    with open(BOOTSTRAP_FROM) as f:
        context = json.load(f)["context"]
    bootstrap = {key: context[key] for key in BOOTSTRAP_ROWS}
    cases = [dict(case, bootstrap=bootstrap) for case in CASES if not only or case["name"] in only]
    subprocess.run(["docker", "cp", os.path.join(HERE, "harness.php"), f"{CONTAINER}:/tmp/service_parser_harness.php"], check=True)
    if any("compose_file" in case for case in cases):
        subprocess.run(["docker", "cp", UPSTREAM, f"{CONTAINER}:/tmp/service-reference.yaml"], check=True)
    os.makedirs(os.path.join(HERE, "expected"), exist_ok=True)
    for case in cases:
        path = f"/tmp/service_parser_case_{case['name']}.json"
        subprocess.run(["docker", "exec", "-i", CONTAINER, "sh", "-c", f"cat > {path}"], input=json.dumps(case), text=True, check=True)
        done = subprocess.run(["docker", "exec", CONTAINER, "php", "/tmp/service_parser_harness.php", path], capture_output=True, text=True)
        out = done.stdout
        if done.returncode != 0 or "{\n" not in out:
            sys.exit(f"{case['name']}: the harness failed:\n{out}{done.stderr}")
        start = out.index("{\n")
        with open(os.path.join(HERE, "expected", case["name"] + ".json"), "w") as f:
            f.write(out[start:])
        subprocess.run(["docker", "exec", "-u", "root", CONTAINER, "rm", "-f", path], check=True)
        print("recorded", case["name"])
    subprocess.run(["docker", "exec", "-u", "root", CONTAINER, "rm", "-f", "/tmp/service_parser_harness.php", "/tmp/service-reference.yaml"], check=True)


if __name__ == "__main__":
    main()
