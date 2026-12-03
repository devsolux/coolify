-- Server-wide state of the managed PostgreSQL. Applied by the agent's PostgreSQL component on every run as the superuser
-- through the local socket; every statement is idempotent.
SET client_min_messages = warning;

-- No role may connect to a database it was not given: CONNECT and TEMPORARY are taken from PUBLIC on the system
-- databases here and on every project database when a project is applied. The superuser is not affected.
REVOKE ALL ON DATABASE postgres FROM PUBLIC;
REVOKE ALL ON DATABASE template1 FROM PUBLIC;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;

-- Query statistics for the health checks (shared_preload_libraries loads the module).
CREATE EXTENSION IF NOT EXISTS pg_stat_statements SCHEMA public;

\connect template1
SET client_min_messages = warning;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
