-- Hardening set on a service, over its env's profile (ikit_core::hardening::Hardening).
ALTER TABLE services ADD COLUMN hardening_json TEXT NOT NULL DEFAULT '{}';
