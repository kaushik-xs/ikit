-- Other services of its workload a service starts after (`["api", "migrate"]`), on top of
-- its registry version's depends_on.
ALTER TABLE services ADD COLUMN depends_on_json TEXT NOT NULL DEFAULT '[]';
