-- ikit:
--   name: workflow-engine-registry
--   description: Tell workflow-engine where authrs and itself are, in its service_registry table (built into ikit; safe to re-run)
--   runs_on: service:postgres
--   params:
--     WF_DATABASE_URL: service.workflow-engine.env.DATABASE_URL
--     AUTHRS_URL: service.authrs.internal_url
--     WORKFLOW_URL: service.workflow-engine.internal_url
--   attach:
--     hook: workflow-registry
--     phase: post-apply
--     services: [workflow-engine, authrs]
--
-- What yotta-infra/new-infra-setup.sh inserted by hand, in workflow-engine's own database
-- (read from its DATABASE_URL). Existing slugs get the current address.
SELECT regexp_replace(:'WF_DATABASE_URL', '^[^/]*//[^/]*/([^?]+).*$', '\1') AS wf_db \gset
\connect :"wf_db"
INSERT INTO public.service_registry (id, slug, name, base_url) VALUES
  (gen_random_uuid(), 'authrs', 'Authentication Service', :'AUTHRS_URL'),
  (gen_random_uuid(), 'workflow', 'Workflow Engine', :'WORKFLOW_URL')
ON CONFLICT (slug) DO UPDATE SET base_url = EXCLUDED.base_url;
