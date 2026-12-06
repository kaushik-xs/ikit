-- Containers a service runs in its workload, over its registry version's replicas (NULL: the registry's).
ALTER TABLE services ADD COLUMN replicas INTEGER CHECK (replicas IS NULL OR replicas >= 1);
