-- Which instance a service's `service:<name>` references reach in its workload, by that name
-- (`{"postgres": "pg-analytics"}`); a name not in it means the instance so named, or the
-- workload's only one of that registry service.
ALTER TABLE services ADD COLUMN uses_json TEXT NOT NULL DEFAULT '{}';
