CREATE TABLE "chunk_manager_servers" (
	"server_uuid" uuid PRIMARY KEY NOT NULL,
	"monitoring" boolean DEFAULT false NOT NULL,
	"import_requested" boolean DEFAULT false NOT NULL,
	"extra_worlds" jsonb DEFAULT '[]'::jsonb NOT NULL,
	"cursor" jsonb DEFAULT '{}'::jsonb NOT NULL,
	"last_run" timestamp,
	"last_error" text,
	CONSTRAINT "chunk_manager_servers_server_uuid_fk" FOREIGN KEY ("server_uuid") REFERENCES "servers"("uuid") ON DELETE CASCADE
);
CREATE TABLE "chunk_manager_signatures" (
	"uuid" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"hash" text NOT NULL,
	"family" text NOT NULL,
	"title" text NOT NULL,
	"sample" text NOT NULL,
	"suspects" jsonb DEFAULT '[]'::jsonb NOT NULL,
	CONSTRAINT "chunk_manager_signatures_hash_unique" UNIQUE("hash")
);
CREATE TABLE "chunk_manager_problems" (
	"uuid" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"server_uuid" uuid NOT NULL,
	"world" text,
	"dimension" text,
	"x" integer NOT NULL,
	"z" integer NOT NULL,
	"signature_uuid" uuid NOT NULL,
	"count" bigint NOT NULL,
	"daily" jsonb DEFAULT '{}'::jsonb NOT NULL,
	"first_seen" timestamp NOT NULL,
	"last_seen" timestamp NOT NULL,
	"is_approximate" boolean DEFAULT false NOT NULL,
	"state" text DEFAULT 'open' NOT NULL,
	"resolved" timestamp,
	"verdict" text,
	"inspected" timestamp,
	CONSTRAINT "chunk_manager_problems_unique" UNIQUE NULLS NOT DISTINCT("server_uuid","world","dimension","x","z","signature_uuid"),
	CONSTRAINT "chunk_manager_problems_dimension_check" CHECK ("dimension" IN ('overworld', 'nether', 'end')),
	CONSTRAINT "chunk_manager_problems_state_check" CHECK ("state" IN ('open', 'ignored', 'resolved')),
	CONSTRAINT "chunk_manager_problems_server_uuid_fk" FOREIGN KEY ("server_uuid") REFERENCES "servers"("uuid") ON DELETE CASCADE,
	CONSTRAINT "chunk_manager_problems_signature_uuid_fk" FOREIGN KEY ("signature_uuid") REFERENCES "chunk_manager_signatures"("uuid") ON DELETE CASCADE
);
CREATE INDEX "chunk_manager_problems_server_uuid_idx" ON "chunk_manager_problems" ("server_uuid","state","last_seen");
CREATE INDEX "chunk_manager_problems_signature_uuid_idx" ON "chunk_manager_problems" ("signature_uuid");
CREATE INDEX "chunk_manager_problems_chunk_idx" ON "chunk_manager_problems" ("x","z");
CREATE TABLE "chunk_manager_scans" (
	"uuid" uuid PRIMARY KEY DEFAULT gen_random_uuid() NOT NULL,
	"server_uuid" uuid NOT NULL,
	"world" text NOT NULL,
	"dimension" text NOT NULL,
	"is_thorough" boolean NOT NULL,
	"status" text NOT NULL,
	"error" text,
	"files_done" integer DEFAULT 0 NOT NULL,
	"files_total" integer DEFAULT 0 NOT NULL,
	"chunks" bigint DEFAULT 0 NOT NULL,
	"faults" integer DEFAULT 0 NOT NULL,
	"findings" jsonb DEFAULT '[]'::jsonb NOT NULL,
	"cancel_requested" boolean DEFAULT false NOT NULL,
	"created_by" uuid,
	"created_by_name" text NOT NULL,
	"heartbeat" timestamp NOT NULL,
	"created" timestamp NOT NULL,
	"ended" timestamp,
	CONSTRAINT "chunk_manager_scans_status_check" CHECK ("status" IN ('running', 'done', 'cancelled', 'failed')),
	CONSTRAINT "chunk_manager_scans_server_uuid_fk" FOREIGN KEY ("server_uuid") REFERENCES "servers"("uuid") ON DELETE CASCADE,
	CONSTRAINT "chunk_manager_scans_created_by_fk" FOREIGN KEY ("created_by") REFERENCES "users"("uuid") ON DELETE SET NULL
);
CREATE UNIQUE INDEX "chunk_manager_scans_running_idx" ON "chunk_manager_scans" ("server_uuid") WHERE "status" = 'running';
