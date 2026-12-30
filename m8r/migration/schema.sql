-- What m8r's migrations make in a new SQLite database. In development, m8r writes this file
-- each time it runs its migrations: `cargo loco db migrate` does, and so does a start. Don't
-- edit it: it follows the migrations.

CREATE TABLE "artifacts" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "name" varchar NOT NULL DEFAULT '',
  "url" varchar NOT NULL DEFAULT '',
  "html" text NOT NULL DEFAULT '',
  "dashboard_id" integer NULL,
  "run_id" integer NULL,
  UNIQUE ("dashboard_id", "name"),
  UNIQUE ("run_id", "name"),
  FOREIGN KEY ("dashboard_id") REFERENCES "dashboards" ("id") ON DELETE CASCADE,
  FOREIGN KEY ("run_id") REFERENCES "runs" ("id") ON DELETE CASCADE,
  CHECK ((url = '') <> (html = '')),
  CHECK ((dashboard_id IS NULL) <> (run_id IS NULL))
);

CREATE TABLE "connections" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "oauth_client_id" integer NOT NULL,
  "scope" varchar NOT NULL,
  "resource" varchar NOT NULL,
  "redirect_uri" varchar NOT NULL,
  "code_challenge" varchar NOT NULL,
  "code_digest" varchar NOT NULL UNIQUE,
  "code_expires_at" timestamp_with_timezone_text NOT NULL,
  "access_digest" varchar NOT NULL DEFAULT '',
  "access_expires_at" timestamp_with_timezone_text NULL,
  "family_digest" varchar NOT NULL DEFAULT '',
  "refresh_digest" varchar NOT NULL DEFAULT '',
  "refresh_expires_at" timestamp_with_timezone_text NULL,
  "last_used_at" timestamp_with_timezone_text NULL,
  FOREIGN KEY ("oauth_client_id") REFERENCES "oauth_clients" ("id") ON DELETE CASCADE
);
CREATE UNIQUE INDEX idx_connections_one_access_digest ON connections (access_digest) WHERE access_digest <> '';
CREATE UNIQUE INDEX idx_connections_one_family_digest ON connections (family_digest) WHERE family_digest <> '';

CREATE TABLE "dashboards" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "name" varchar NOT NULL DEFAULT '' UNIQUE
);

CREATE TABLE "errors" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "subject" varchar NOT NULL,
  "message" text NOT NULL DEFAULT '',
  "cleared_at" timestamp_with_timezone_text NULL,
  "run_id" integer NULL,
  FOREIGN KEY ("run_id") REFERENCES "runs" ("id") ON DELETE SET NULL ON UPDATE NO ACTION
);
CREATE UNIQUE INDEX idx_errors_one_open ON errors (subject) WHERE cleared_at IS NULL;

CREATE TABLE "oauth_clients" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "client_id" varchar NOT NULL UNIQUE,
  "client_name" varchar NOT NULL DEFAULT '',
  "redirect_uris" text NOT NULL DEFAULT ''
);

CREATE TABLE "passkeys" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "name" varchar NOT NULL DEFAULT '',
  "credential_id" varchar NOT NULL UNIQUE,
  "credential" text NOT NULL,
  "last_used_at" timestamp_with_timezone_text NULL
);

CREATE TABLE "repos" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "path" varchar NOT NULL UNIQUE,
  "url" varchar NOT NULL DEFAULT ''
);
CREATE UNIQUE INDEX idx_repos_one_url ON repos (url) WHERE url <> '';

CREATE TABLE "runs" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "name" varchar NOT NULL,
  "repo" varchar NOT NULL,
  "status" varchar NOT NULL DEFAULT 'queued',
  "input" text NOT NULL DEFAULT '',
  "output" text NOT NULL DEFAULT '',
  "error" text NOT NULL DEFAULT '',
  "started_at" timestamp_with_timezone_text NULL,
  "finished_at" timestamp_with_timezone_text NULL,
  "command" varchar NOT NULL DEFAULT '',
  "task_id" bigint REFERENCES "tasks" (id) ON DELETE SET NULL,
  repo_id bigint REFERENCES repos (id) ON DELETE SET NULL,
  "prompt" text NOT NULL DEFAULT ''
);
CREATE INDEX "idx_runs_status" ON "runs" ("status");

CREATE TABLE "sessions" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "digest" varchar NOT NULL UNIQUE,
  "passkey_id" integer NULL,
  "by_code" boolean NOT NULL DEFAULT FALSE,
  "last_used_at" timestamp_with_timezone_text NOT NULL,
  "expires_at" timestamp_with_timezone_text NOT NULL,
  FOREIGN KEY ("passkey_id") REFERENCES "passkeys" ("id") ON DELETE CASCADE
);

CREATE TABLE "settings" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "username" varchar NOT NULL DEFAULT '',
  "dotfiles_repo" varchar NOT NULL DEFAULT '',
  "repos_dir" varchar NOT NULL DEFAULT '~/git',
  "ssh_public_key" varchar NOT NULL DEFAULT '',
  "ssh_private_key" text NOT NULL DEFAULT '',
  "fqdn" varchar NOT NULL DEFAULT '',
  "memory_limit_gb" integer NULL,
  "tools_updated_at" timestamp_with_timezone_text NULL,
  CHECK (id = 1),
  CHECK (memory_limit_gb > 0)
);

CREATE TABLE "sign_in_codes" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "digest" varchar NOT NULL UNIQUE,
  "session_id" integer NULL,
  "expires_at" timestamp_with_timezone_text NOT NULL,
  "used_at" timestamp_with_timezone_text NULL,
  FOREIGN KEY ("session_id") REFERENCES "sessions" ("id") ON DELETE CASCADE
);

CREATE TABLE "task_repos" (
  "task_id" integer NOT NULL,
  "repo_id" integer NOT NULL,
  PRIMARY KEY ("task_id", "repo_id"),
  FOREIGN KEY ("task_id") REFERENCES "tasks" ("id") ON DELETE CASCADE ON UPDATE CASCADE,
  FOREIGN KEY ("repo_id") REFERENCES "repos" ("id") ON DELETE RESTRICT ON UPDATE CASCADE
);

CREATE TABLE "tasks" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "name" varchar NOT NULL UNIQUE,
  "category" varchar NOT NULL DEFAULT '',
  "max_items" integer NOT NULL DEFAULT 0,
  "command" varchar NOT NULL DEFAULT '',
  "prompt" text NOT NULL DEFAULT '',
  "enabled" boolean NOT NULL DEFAULT TRUE,
  "action" varchar NOT NULL DEFAULT 'all',
  "schedule" varchar NOT NULL DEFAULT '',
  "builtin" boolean NOT NULL DEFAULT FALSE
);

CREATE TABLE "tokens" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "name" varchar NOT NULL UNIQUE,
  "digest" varchar NOT NULL UNIQUE,
  "scope" varchar NOT NULL
);

CREATE TABLE "tools" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "name" varchar NOT NULL UNIQUE,
  "version" varchar NOT NULL DEFAULT '',
  "installed" boolean NULL,
  "status" text NOT NULL DEFAULT '',
  "signed_in" boolean NULL,
  "error" text NOT NULL DEFAULT '',
  "checked_at" timestamp_with_timezone_text NULL
);

CREATE TABLE "watchlist_items" (
  "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
  "url" varchar NOT NULL UNIQUE,
  "repo_id" integer NOT NULL,
  "category" varchar NOT NULL,
  "priority" varchar NOT NULL DEFAULT 'medium',
  "note" varchar NOT NULL DEFAULT '',
  "title" varchar NOT NULL DEFAULT '',
  "checked_at" timestamp_with_timezone_text NULL,
  action varchar NOT NULL DEFAULT '',
  FOREIGN KEY ("repo_id") REFERENCES "repos" ("id") ON DELETE RESTRICT ON UPDATE CASCADE
);
