-- ikit:
--   name: workflow-engine-registry
--   description: Tell workflow-engine where every backend of the workload is, in its service_registry table (built into ikit; safe to re-run)
--   runs_on: service:postgres
--   params:
--     WF_DATABASE_URL: service.workflow-engine.env.DATABASE_URL
--     AUTHRS_URL: service.authrs.internal_url
--     WORKFLOW_URL: service.workflow-engine.internal_url
--     CORE_URL: { from: service.core.internal_url, default: "" }
--     KIT_URL: { from: service.service-kit.internal_url, default: "" }
--     DECISION_HUB_URL: { from: service.decision-hub.internal_url, default: "" }
--     LOAD_OPTIMIZER_URL: { from: service.load-optimizer.internal_url, default: "" }
--     SIMULATION_URL: { from: service.simulation-service-v2.internal_url, default: "" }
--     YARD_RECOM_URL: { from: service.yard-recom.internal_url, default: "" }
--     MESSAGE_FLOW_URL: { from: service.message-flow.internal_url, default: "" }
--     COMMON_SERVICES_URL: { from: service.common-services.internal_url, default: "" }
--     SOCKUDO_URL: { from: service.sockudo.internal_url, default: "" }
--   attach:
--     hook: workflow-registry
--     phase: post-apply
--     services: [workflow-engine, authrs]
--
-- The slugs yotta-infra's siemens-prod-cpm/service-registry.sql writes, in workflow-engine's
-- own database (read from its DATABASE_URL): one row per backend this workload runs, at its
-- internal URL (a service the workload lacks is left out, and its row left alone). Core is
-- the `core` service or, in registries that call it that, `service-kit`. Existing slugs get
-- the current name and address, so a database restored from another stack is repointed.
SELECT regexp_replace(:'WF_DATABASE_URL', '^[^/]*//[^/]*/([^?]+).*$', '\1') AS wf_db \gset
\connect :"wf_db"
INSERT INTO public.service_registry (slug, name, base_url)
SELECT slug, name, rtrim(url, '/') FROM (VALUES
  ('authrs', 'Auth', :'AUTHRS_URL'),
  ('workflow', 'Workflow Engine', :'WORKFLOW_URL'),
  ('core', 'Core', coalesce(nullif(:'CORE_URL', ''), :'KIT_URL')),
  ('decision-hub', 'Decision-Hub', :'DECISION_HUB_URL'),
  ('load-optimizer', 'Load Optimizer', :'LOAD_OPTIMIZER_URL'),
  ('simulation', 'Simulation', :'SIMULATION_URL'),
  ('yard-recom', 'Yard-Recommendation', :'YARD_RECOM_URL'),
  ('message-flow', 'Message-Flow', :'MESSAGE_FLOW_URL'),
  ('common-service', 'Common Service', :'COMMON_SERVICES_URL'),
  ('socket', 'Sockudo', :'SOCKUDO_URL')
) AS s (slug, name, url)
WHERE url <> ''
ON CONFLICT (slug) DO UPDATE
  SET name = EXCLUDED.name, base_url = EXCLUDED.base_url, updated_at = now()
  WHERE service_registry.name IS DISTINCT FROM EXCLUDED.name
     OR service_registry.base_url IS DISTINCT FROM EXCLUDED.base_url;
SELECT slug, base_url FROM public.service_registry ORDER BY slug;
