UPDATE "chunk_manager_operations" SET "status" = 'failed' WHERE "status" = 'kept';
ALTER TABLE "chunk_manager_operations" DROP CONSTRAINT "chunk_manager_operations_status_check";
ALTER TABLE "chunk_manager_operations" ADD CONSTRAINT "chunk_manager_operations_status_check" CHECK ("status" IN ('running', 'done', 'failed', 'interrupted', 'rolled_back'));

ALTER TABLE "chunk_manager_signatures" ADD COLUMN "title" text, ADD COLUMN "sample" text;
UPDATE "chunk_manager_signatures" AS "signatures"
SET "title" = "samples"."title", "sample" = "samples"."sample"
FROM "chunk_manager_samples" AS "samples" WHERE "samples"."signature_uuid" = "signatures"."uuid";
DELETE FROM "chunk_manager_signatures" WHERE "sample" IS NULL;
ALTER TABLE "chunk_manager_signatures" ALTER COLUMN "title" SET NOT NULL, ALTER COLUMN "sample" SET NOT NULL;
DROP TABLE "chunk_manager_samples";
