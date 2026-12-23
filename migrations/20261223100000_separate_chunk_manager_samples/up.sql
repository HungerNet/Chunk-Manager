CREATE TABLE "chunk_manager_samples" (
	"server_uuid" uuid NOT NULL,
	"signature_uuid" uuid NOT NULL,
	"title" text NOT NULL,
	"sample" text NOT NULL,
	"is_foreign" boolean DEFAULT false NOT NULL,
	CONSTRAINT "chunk_manager_samples_pk" PRIMARY KEY("server_uuid","signature_uuid"),
	CONSTRAINT "chunk_manager_samples_server_uuid_fk" FOREIGN KEY ("server_uuid") REFERENCES "servers"("uuid") ON DELETE CASCADE,
	CONSTRAINT "chunk_manager_samples_signature_uuid_fk" FOREIGN KEY ("signature_uuid") REFERENCES "chunk_manager_signatures"("uuid") ON DELETE CASCADE
);
CREATE INDEX "chunk_manager_samples_signature_uuid_idx" ON "chunk_manager_samples" ("signature_uuid");
-- Nothing tells which server the example of a shared error came from.
INSERT INTO "chunk_manager_samples" ("server_uuid", "signature_uuid", "title", "sample", "is_foreign")
SELECT "servers"."server_uuid", "signatures"."uuid", "signatures"."title", "signatures"."sample",
	COUNT(*) OVER (PARTITION BY "signatures"."uuid") > 1
FROM "chunk_manager_signatures" AS "signatures"
JOIN (SELECT DISTINCT "server_uuid", "signature_uuid" FROM "chunk_manager_problems") AS "servers"
	ON "servers"."signature_uuid" = "signatures"."uuid";
ALTER TABLE "chunk_manager_signatures" DROP COLUMN "title", DROP COLUMN "sample";

ALTER TABLE "chunk_manager_operations" DROP CONSTRAINT "chunk_manager_operations_status_check";
ALTER TABLE "chunk_manager_operations" ADD CONSTRAINT "chunk_manager_operations_status_check" CHECK ("status" IN ('running', 'done', 'failed', 'kept', 'interrupted', 'rolled_back'));
UPDATE "chunk_manager_operations" SET "status" = 'kept'
WHERE "status" = 'failed' AND "step" IN ('swapping', 'verifying')
	AND "error" = 'The files were left as they were after the interruption.';
