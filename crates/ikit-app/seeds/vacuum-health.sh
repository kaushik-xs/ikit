#!/usr/bin/env bash
# ikit:
#   name: vacuum-health
#   description: Read-only vacuum and wraparound health report for the workload's postgres, with a suggested VACUUM plan (built into ikit; changes nothing)
#   runs_on: target
#   params:
#     CONTAINER: service.postgres.container
#     PGUSER: { from: service.postgres.env.POSTGRES_USER, default: postgres }
#   timeout: 900
#   idempotent: true
#
# Built into ikit, from yotta-infra/scripts/database/vacuum. Not a hook: run it when you
# want the report, `ikit script run vacuum-health --wl <workload>`; arguments after `--` are
# the options below (`-- -p` prints only the plan, `-- -d core,wf -A` narrows it).
# README.md below means yotta-infra/scripts/database/vacuum/README.md.
# =============================================================================
# vacuum-health.sh — READ-ONLY vacuum / wraparound health report for a
# dockerised Postgres, plus a suggested VACUUM plan you run yourself.
#
# Answers, per database and per table:
#   - how close is it to transaction-ID (and multixact) wraparound?
#   - has autovacuum / autoanalyze actually run, and when?
#   - is autovacuum keeping up with dead tuples, or disabled on the table?
#   - is something (old transaction, prepared xact, replication slot) holding
#     the xmin horizon back so that VACUUM cannot freeze anything?
#
# This script writes NOTHING. Every psql session runs with
# default_transaction_read_only=on, so a stray write would fail with 25006.
# The VACUUM plan is printed, never executed — see README.md for running it.
#
#   ./vacuum-health.sh -c prod-postgres                 # full report
#   ./vacuum-health.sh -c prod-postgres | tee report.txt
#   ./vacuum-health.sh -c prod-postgres -p > plan.sql   # plan only (SQL)
#   ./vacuum-health.sh -c prod-postgres -d core,wf -n 50 -A
#
# Options:
#   -c NAME   postgres container (required)
#   -U USER   superuser to connect as (default: postgres, or $PGUSER)
#   -d LIST   only these databases, comma-separated (default: all connectable)
#   -n N      max tables listed per database (default: 25)
#   -A        list every table, not only the flagged ones
#   -p        print only the suggested VACUUM plan, as psql-runnable SQL
#
# $PGPASSWORD is passed into the container if set (not needed for the local
# socket on the stock postgres images).
#
# Exit code: 0 healthy/watch, 1 HIGH risk or autovacuum behind, 2 CRITICAL.
# =============================================================================
set -uo pipefail

CONTAINER="${CONTAINER:-}"
PGUSER="${PGUSER:-postgres}"
ONLY_DBS=""
TOP=25
ALL=0
PLAN_ONLY=0

while getopts ":c:U:d:n:Aph" opt; do
  case "$opt" in
    c) CONTAINER="$OPTARG" ;;
    U) PGUSER="$OPTARG" ;;
    d) ONLY_DBS="$OPTARG" ;;
    n) TOP="$OPTARG" ;;
    A) ALL=1 ;;
    p) PLAN_ONLY=1 ;;
    h) sed -n '16,49p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    \?) echo "unknown option: -$OPTARG" >&2; exit 64 ;;
    :)  echo "option -$OPTARG needs a value" >&2; exit 64 ;;
  esac
done

[[ "$TOP" =~ ^[0-9]+$ ]] || { echo "-n must be a number" >&2; exit 64; }

if [[ -t 1 && $PLAN_ONLY -eq 0 ]]; then H="\033[1;36m"; K="\033[1;32m"; W="\033[1;33m"; E="\033[1;31m"; D="\033[2m"; R="\033[0m"
else H=""; K=""; W=""; E=""; D=""; R=""; fi
die()  { echo -e "${E}✗ $*${R}" >&2; exit 3; }
hdr()  { [[ $PLAN_ONLY -eq 1 ]] && return; echo; echo -e "${H}── $* ${R}"; }
say()  { [[ $PLAN_ONLY -eq 1 ]] && return; echo -e "$*"; }

[[ -n "$CONTAINER" ]] || die "-c <container> is required (e.g. -c prod-postgres). -h for help."
command -v docker >/dev/null 2>&1 || die "'docker' is not installed."
docker inspect -f '{{.State.Running}}' "$CONTAINER" 2>/dev/null | grep -qx true \
  || die "container '$CONTAINER' is not running."

# No -i: stdin stays closed so this is safe inside `while read` loops.
# PGOPTIONS pins every session read-only; statement_timeout bounds each query.
q() {
  local db="$1"; shift
  docker exec \
    -e PGOPTIONS='-c default_transaction_read_only=on -c statement_timeout=120s -c lock_timeout=5s' \
    ${PGPASSWORD:+-e PGPASSWORD} \
    "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U "$PGUSER" -d "$db" "$@"
}
table() { q "$1" -P footer=off -P null='-' -c "$2"; }   # aligned output
val()   { q "$1" -At -c "$2"; }                          # bare value(s)

ver="$(val postgres "SELECT current_setting('server_version_num')")" \
  || die "cannot connect to '$CONTAINER' as $PGUSER."
(( ver >= 140000 )) || die "server_version_num=$ver: this script needs PostgreSQL 14+ (vacuum_failsafe_age)."

# ── per-table classification, shared by the report and the plan ─────────────
# Effective thresholds honour per-table reloptions. The dead-tuple trigger is
# what autovacuum itself uses: threshold + scale_factor * reltuples, capped by
# autovacuum_vacuum_max_threshold on PG 18+.
REL_CTE="
WITH cfg AS (
  SELECT current_setting('autovacuum_freeze_max_age')::bigint             AS fma,
         current_setting('autovacuum_multixact_freeze_max_age')::bigint   AS mfma,
         current_setting('vacuum_failsafe_age')::bigint                   AS fsa,
         current_setting('vacuum_multixact_failsafe_age')::bigint         AS mfsa,
         current_setting('autovacuum_vacuum_threshold')::float8           AS vt,
         current_setting('autovacuum_vacuum_scale_factor')::float8        AS vsf,
         nullif(current_setting('autovacuum_vacuum_max_threshold', true), '')::float8 AS vmax,
         current_setting('autovacuum_analyze_threshold')::float8          AS at,
         current_setting('autovacuum_analyze_scale_factor')::float8       AS asf,
         current_setting('autovacuum')::bool                              AS av_on
), opt AS (
  SELECT c.oid, o.option_name AS k, o.option_value AS v
  FROM pg_class c, pg_options_to_table(c.reloptions) o
  WHERE c.reloptions IS NOT NULL
), rel AS (
  SELECT c.oid,
         format('%I.%I', n.nspname, c.relname)                                       AS tbl,
         c.relpersistence = 't'                                                     AS is_temp,
         n.nspname IN ('pg_catalog', 'information_schema')                          AS is_sys,
         greatest(c.reltuples, 0)                                                   AS reltuples,
         greatest(age(c.relfrozenxid), coalesce(age(tc.relfrozenxid), 0))::bigint   AS xid_age,
         greatest(mxid_age(c.relminmxid), coalesce(mxid_age(tc.relminmxid), 0))::bigint AS mxid_age,
         pg_total_relation_size(c.oid)                                              AS bytes,
         (SELECT v::bool    FROM opt WHERE opt.oid = c.oid AND k = 'autovacuum_enabled')               AS o_enabled,
         (SELECT v::bigint  FROM opt WHERE opt.oid = c.oid AND k = 'autovacuum_freeze_max_age')        AS o_fma,
         (SELECT v::bigint  FROM opt WHERE opt.oid = c.oid AND k = 'autovacuum_multixact_freeze_max_age') AS o_mfma,
         (SELECT v::float8  FROM opt WHERE opt.oid = c.oid AND k = 'autovacuum_vacuum_threshold')      AS o_vt,
         (SELECT v::float8  FROM opt WHERE opt.oid = c.oid AND k = 'autovacuum_vacuum_scale_factor')   AS o_vsf,
         (SELECT v::float8  FROM opt WHERE opt.oid = c.oid AND k = 'autovacuum_analyze_threshold')     AS o_at,
         (SELECT v::float8  FROM opt WHERE opt.oid = c.oid AND k = 'autovacuum_analyze_scale_factor')  AS o_asf
  FROM pg_class c
  JOIN pg_namespace n ON n.oid = c.relnamespace
  LEFT JOIN pg_class tc ON tc.oid = c.reltoastrelid
  WHERE c.relkind IN ('r', 'm')
), x AS (
  SELECT r.*, s.n_live_tup, s.n_dead_tup, s.n_mod_since_analyze,
         s.last_vacuum, s.last_autovacuum, s.last_analyze, s.last_autoanalyze,
         s.vacuum_count, s.autovacuum_count, s.autoanalyze_count,
         least(r.o_fma, cfg.fma)                                   AS eff_fma,  -- a reloption can only lower it
         least(r.o_mfma, cfg.mfma)                                 AS eff_mfma,
         cfg.fsa, cfg.mfsa,
         least(coalesce(r.o_vt, cfg.vt) + coalesce(r.o_vsf, cfg.vsf) * r.reltuples,
               CASE WHEN cfg.vmax > 0 THEN cfg.vmax END)::bigint   AS vac_trigger,
         (coalesce(r.o_at, cfg.at) + coalesce(r.o_asf, cfg.asf) * r.reltuples)::bigint AS ana_trigger,
         cfg.av_on AND coalesce(r.o_enabled, true)                 AS av_enabled,
         greatest(s.last_autovacuum, s.last_vacuum)                AS last_any_vac,
         greatest(s.last_autoanalyze, s.last_analyze)              AS last_any_ana
  FROM rel r CROSS JOIN cfg
  LEFT JOIN pg_stat_all_tables s ON s.relid = r.oid
), c AS (
  SELECT x.*,
    CASE WHEN xid_age >= fsa  OR mxid_age >= mfsa OR xid_age >= 1500000000 THEN 'CRITICAL'
         WHEN xid_age >= eff_fma OR mxid_age >= eff_mfma                 THEN 'HIGH'
         WHEN xid_age >= 0.75 * eff_fma OR mxid_age >= 0.75 * eff_mfma   THEN 'WATCH'
         ELSE 'OK' END                                                    AS wrap_risk,
    CASE WHEN is_temp                                                     THEN 'TEMP'
         WHEN NOT av_enabled                                              THEN 'DISABLED'
         WHEN n_dead_tup > vac_trigger
              AND coalesce(last_any_vac, '-infinity') < now() - interval '1 day' THEN 'BEHIND'
         WHEN last_any_vac IS NULL AND NOT is_sys
              AND coalesce(n_live_tup, 0) + coalesce(n_dead_tup, 0) > 0  THEN 'NEVER'
         ELSE 'OK' END                                                    AS av_status,
    NOT is_sys AND (
      (n_mod_since_analyze > ana_trigger
         AND coalesce(last_any_ana, '-infinity') < now() - interval '1 day')
      OR (last_any_ana IS NULL AND coalesce(n_live_tup, 0) > 0))           AS needs_analyze
  FROM x
)
"

# ── plan: suggested statements, most urgent first ────────────────────────────
PLAN_SQL="$REL_CTE
, p AS (
  SELECT *,
    CASE WHEN wrap_risk = 'CRITICAL' THEN 1
         WHEN wrap_risk = 'HIGH'     THEN 2
         WHEN av_status IN ('DISABLED', 'TEMP') AND wrap_risk <> 'OK' THEN 2
         WHEN av_status = 'BEHIND'   THEN 3
         WHEN wrap_risk = 'WATCH'    THEN 4
         WHEN av_status = 'DISABLED' THEN 5
         ELSE 6 END AS prio,
    concat_ws(', ',
      CASE WHEN wrap_risk <> 'OK' THEN 'wraparound ' || wrap_risk END,
      CASE WHEN av_status <> 'OK' AND av_status <> 'NEVER' THEN 'autovacuum ' || av_status END,
      CASE WHEN needs_analyze THEN 'stale stats' END) AS why,
    CASE
      WHEN is_temp THEN
        '-- temp table: only its own session can vacuum it. End that session, or DROP it if orphaned.'
      WHEN wrap_risk <> 'OK' THEN
        format('VACUUM (FREEZE, VERBOSE%s) %s;', CASE WHEN needs_analyze THEN ', ANALYZE' END, tbl)
        || CASE WHEN NOT av_enabled THEN E'\n-- autovacuum is off for this table; review:  ALTER TABLE ' || tbl || ' RESET (autovacuum_enabled);' ELSE '' END
      WHEN av_status = 'BEHIND' THEN format('VACUUM (VERBOSE, ANALYZE) %s;', tbl)
      WHEN av_status = 'DISABLED' THEN
        '-- autovacuum is off for this table; review:  ALTER TABLE ' || tbl || ' RESET (autovacuum_enabled);'
        || CASE WHEN needs_analyze THEN E'\nANALYZE (VERBOSE) ' || tbl || ';' ELSE '' END
      ELSE format('ANALYZE (VERBOSE) %s;', tbl)
    END AS stmt
  FROM c
  WHERE wrap_risk <> 'OK' OR av_status IN ('BEHIND', 'DISABLED', 'TEMP') OR needs_analyze
)
SELECT line FROM (
  -- user tables (and anything with an autovacuum problem): one statement each
  SELECT prio, xid_age, n_dead_tup, NOT is_sys AS usr,
         format(E'-- [P%s %s] xid_age=%sM (%s%% of wraparound)  mxid_age=%sM  dead=%s  last_vac=%s  size=%s\\n%s',
           prio, why, round(xid_age / 1e6, 1), round(100.0 * xid_age / 2147483648, 1),
           round(mxid_age / 1e6, 1), coalesce(n_dead_tup, 0),
           coalesce(to_char(last_any_vac, 'YYYY-MM-DD HH24:MI'), 'never'),
           pg_size_pretty(bytes), stmt) AS line
  FROM p WHERE NOT is_sys OR av_status <> 'OK'
  UNION ALL
  -- system catalogs that only need freezing: one multi-table VACUUM per level
  SELECT prio, max(xid_age), 0, false,
         format(E'-- [P%s wraparound %s] %s system catalogs, oldest xid_age=%sM (%s%% of wraparound)  size=%s\\nVACUUM (FREEZE, VERBOSE)\\n  %s;',
           prio, min(wrap_risk), count(*), round(max(xid_age) / 1e6, 1),
           round(100.0 * max(xid_age) / 2147483648, 1), pg_size_pretty(sum(bytes)),
           string_agg(tbl, E',\\n  ' ORDER BY xid_age DESC))
  FROM p WHERE is_sys AND av_status = 'OK'
  GROUP BY prio
) z
ORDER BY prio, usr DESC, xid_age DESC, n_dead_tup DESC NULLS LAST;
"

# ── which databases ──────────────────────────────────────────────────────────
mapfile -t DBS < <(val postgres "SELECT datname FROM pg_database WHERE datallowconn ORDER BY datname")
if [[ -n "$ONLY_DBS" ]]; then
  IFS=',' read -ra want <<<"$ONLY_DBS"
  sel=()
  for w in "${want[@]}"; do
    printf '%s\n' "${DBS[@]}" | grep -qxF "$w" && sel+=("$w") || echo "!  database '$w' not found or not connectable — skipped" >&2
  done
  DBS=("${sel[@]}")
fi
(( ${#DBS[@]} )) || die "no databases to check."

# ── plan-only mode ───────────────────────────────────────────────────────────
if [[ $PLAN_ONLY -eq 1 ]]; then
  echo "-- vacuum plan for container '$CONTAINER', generated $(date -u '+%Y-%m-%d %H:%M UTC') by vacuum-health.sh"
  echo "-- REVIEW BEFORE RUNNING. Off-peak. Outside a transaction (no BEGIN). See README.md."
  echo "\\set ON_ERROR_STOP on"
  echo "\\timing on"
  for db in "${DBS[@]}"; do
    body="$(val "$db" "$PLAN_SQL")" || { echo "-- ! could not read database $db"; continue; }
    [[ -z "$body" ]] && { echo; echo "-- $db: nothing to do"; continue; }
    echo; echo "\\connect $db"; echo "$body"
  done
  exit 0
fi

# ── report ───────────────────────────────────────────────────────────────────
say "${H}Vacuum / wraparound health — container ${CONTAINER} — $(date -u '+%Y-%m-%d %H:%M UTC')${R}"
say "${D}read-only; nothing here changes the server${R}"

hdr "1. Server"
table postgres "
SELECT version() AS version,
       pg_postmaster_start_time()::timestamp(0)                      AS started,
       (now() - pg_postmaster_start_time())::interval(0)             AS uptime,
       current_setting('autovacuum')                                 AS autovacuum,
       current_setting('track_counts')                               AS track_counts,
       (SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'autovacuum launcher') AS launcher,
       (SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'autovacuum worker')   AS workers_busy"

av="$(val postgres "SELECT current_setting('autovacuum')::bool AND current_setting('track_counts')::bool")"
[[ "$av" == "t" ]] || say "${E}✗ autovacuum or track_counts is OFF — nothing is vacuuming this server automatically.${R}"
[[ "$(val postgres "SELECT count(*) FROM pg_stat_activity WHERE backend_type='autovacuum launcher'")" == "0" ]] \
  && say "${E}✗ no autovacuum launcher process is running.${R}"

hdr "2. Autovacuum settings (non-default values marked *)"
table postgres "
SELECT name, setting || coalesce(' ' || unit, '') AS value,
       CASE WHEN source NOT IN ('default', 'override') THEN '*' ELSE '' END AS changed
FROM pg_settings
WHERE name IN ('autovacuum', 'track_counts', 'autovacuum_max_workers', 'autovacuum_worker_slots',
               'autovacuum_naptime', 'autovacuum_vacuum_threshold', 'autovacuum_vacuum_scale_factor',
               'autovacuum_vacuum_max_threshold', 'autovacuum_vacuum_insert_threshold',
               'autovacuum_vacuum_insert_scale_factor', 'autovacuum_analyze_threshold',
               'autovacuum_analyze_scale_factor', 'autovacuum_freeze_max_age',
               'autovacuum_multixact_freeze_max_age', 'vacuum_freeze_min_age', 'vacuum_freeze_table_age',
               'vacuum_failsafe_age', 'vacuum_multixact_failsafe_age', 'autovacuum_vacuum_cost_delay',
               'autovacuum_vacuum_cost_limit', 'vacuum_cost_limit', 'maintenance_work_mem',
               'autovacuum_work_mem', 'log_autovacuum_min_duration')
ORDER BY name"

hdr "3. Wraparound by database (2^31 ≈ 2147M is the hard limit; autovacuum forces a freeze at autovacuum_freeze_max_age)"
table postgres "
SELECT d.datname,
       round(age(d.datfrozenxid) / 1e6, 1)                                                  AS xid_age_m,
       round(100.0 * age(d.datfrozenxid) / 2147483648, 1)                                   AS pct_wrap,
       round(100.0 * age(d.datfrozenxid) / current_setting('autovacuum_freeze_max_age')::bigint) AS pct_freeze_max,
       round(mxid_age(d.datminmxid) / 1e6, 1)                                               AS mxid_age_m,
       CASE WHEN age(d.datfrozenxid) >= least(current_setting('vacuum_failsafe_age')::bigint, 1500000000) THEN 'CRITICAL'
            WHEN age(d.datfrozenxid) >= current_setting('autovacuum_freeze_max_age')::bigint THEN 'HIGH'
            WHEN age(d.datfrozenxid) >= 0.75 * current_setting('autovacuum_freeze_max_age')::bigint THEN 'WATCH'
            ELSE 'OK' END                                                                   AS risk,
       s.stats_reset::timestamp(0)                                                          AS stats_reset,
       pg_size_pretty(pg_database_size(d.datname))                                          AS size
FROM pg_database d
LEFT JOIN pg_stat_database s ON s.datid = d.oid
ORDER BY age(d.datfrozenxid) DESC"
say "${D}  Empty last_autovacuum below can also mean the stats were reset (see stats_reset): a crash, an"
say "  immediate shutdown, or a fresh restore all wipe them. It does not always mean autovacuum never ran.${R}"

hdr "4. What holds the xmin horizon back (VACUUM cannot freeze or clean past these)"
say "${D}  oldest transactions / snapshots:${R}"
table postgres "
SELECT pid, datname, usename, backend_type, state,
       greatest(age(backend_xid), age(backend_xmin)) AS xmin_age,
       (now() - xact_start)::interval(0)             AS xact_for,
       left(regexp_replace(query, '\s+', ' ', 'g'), 70) AS query
FROM pg_stat_activity
WHERE backend_xid IS NOT NULL OR backend_xmin IS NOT NULL
ORDER BY greatest(age(backend_xid), age(backend_xmin)) DESC NULLS LAST
LIMIT 8"
say "${D}  prepared transactions:${R}"
table postgres "SELECT gid, database, owner, prepared::timestamp(0), age(transaction) AS xid_age FROM pg_prepared_xacts ORDER BY age(transaction) DESC"
say "${D}  replication slots:${R}"
table postgres "SELECT slot_name, slot_type, database, active, age(xmin) AS xmin_age, age(catalog_xmin) AS catalog_xmin_age FROM pg_replication_slots ORDER BY greatest(age(xmin), age(catalog_xmin)) DESC NULLS LAST"

hdr "5. Vacuums running right now"
table postgres "
SELECT p.pid, p.datname, a.backend_type,
       left(regexp_replace(a.query, '\s+', ' ', 'g'), 80)        AS what,
       a.query ILIKE '%wraparound%'                              AS anti_wrap,
       p.phase,
       CASE WHEN p.heap_blks_total > 0 THEN round(100.0 * p.heap_blks_scanned / p.heap_blks_total, 1) END AS pct_scanned,
       (now() - a.xact_start)::interval(0)                       AS running_for,
       a.wait_event_type || ':' || a.wait_event                  AS waiting_on
FROM pg_stat_progress_vacuum p
JOIN pg_stat_activity a USING (pid)
ORDER BY a.xact_start"

WORST=0
for db in "${DBS[@]}"; do
  hdr "6. Database ${db}"

  sum="$(val "$db" "$REL_CTE
    SELECT count(*) FILTER (WHERE wrap_risk = 'CRITICAL'),
           count(*) FILTER (WHERE wrap_risk = 'HIGH'),
           count(*) FILTER (WHERE wrap_risk = 'WATCH'),
           count(*) FILTER (WHERE av_status = 'BEHIND'),
           count(*) FILTER (WHERE av_status = 'DISABLED'),
           count(*) FILTER (WHERE av_status = 'NEVER'),
           count(*) FILTER (WHERE needs_analyze),
           count(*),
           coalesce(to_char(max(last_autovacuum), 'YYYY-MM-DD HH24:MI'), 'never'),
           coalesce(to_char(max(last_autoanalyze), 'YYYY-MM-DD HH24:MI'), 'never')
    FROM c")" || { say "${E}✗ could not read ${db}${R}"; continue; }
  IFS='|' read -r n_crit n_high n_watch n_behind n_dis n_never n_ana n_all last_av last_aa <<<"$sum"

  say "  tables (incl. catalogs): ${n_all}   newest autovacuum: ${last_av}   newest autoanalyze: ${last_aa}"
  line="  wraparound: "
  (( n_crit ))  && line+="${E}${n_crit} CRITICAL${R}  "
  (( n_high ))  && line+="${E}${n_high} HIGH${R}  "
  (( n_watch )) && line+="${W}${n_watch} WATCH${R}  "
  (( n_crit + n_high + n_watch )) || line+="${K}all OK${R}"
  say "$line"
  say "  autovacuum: ${n_behind} behind, ${n_dis} disabled, ${n_never} never vacuumed (since stats reset); ${n_ana} need ANALYZE"

  (( n_crit )) && WORST=2
  (( WORST < 1 && (n_high || n_behind) )) && WORST=1

  if (( ALL )); then where="TRUE"
  else where="wrap_risk <> 'OK' OR av_status <> 'OK' OR needs_analyze"; fi

  table "$db" "$REL_CTE
SELECT wrap_risk                                                      AS risk,
       tbl                                                            AS \"table\",
       pg_size_pretty(bytes)                                          AS size,
       round(xid_age / 1e6, 1)                                        AS xid_age_m,
       round(100.0 * xid_age / 2147483648, 1)                         AS pct_wrap,
       round(100.0 * xid_age / eff_fma)                               AS pct_fmax,
       round(mxid_age / 1e6, 1)                                       AS mxid_m,
       n_dead_tup                                                     AS dead,
       vac_trigger                                                    AS av_trigger,
       to_char(last_autovacuum,  'YYYY-MM-DD HH24:MI')                AS last_autovacuum,
       to_char(last_vacuum,      'YYYY-MM-DD HH24:MI')                AS last_vacuum,
       to_char(last_autoanalyze, 'YYYY-MM-DD HH24:MI')                AS last_autoanalyze,
       autovacuum_count                                               AS av_runs,
       av_status                                                      AS autovac,
       CASE WHEN needs_analyze THEN 'yes' ELSE '' END                 AS analyze
FROM c
WHERE $where
ORDER BY CASE wrap_risk WHEN 'CRITICAL' THEN 1 WHEN 'HIGH' THEN 2 WHEN 'WATCH' THEN 3 ELSE 4 END,
         is_sys,
         CASE av_status WHEN 'BEHIND' THEN 1 WHEN 'DISABLED' THEN 2 WHEN 'TEMP' THEN 3 ELSE 4 END,
         xid_age DESC
LIMIT $TOP"
done

hdr "7. Suggested plan (not executed — save with  -p > plan.sql, review, then see README.md)"
for db in "${DBS[@]}"; do
  body="$(val "$db" "$PLAN_SQL")" || continue
  [[ -z "$body" ]] && continue
  echo; echo "\\connect $db"; echo "$body"
done

hdr "Verdict"
case $WORST in
  2) say "${E}✗ CRITICAL: at least one table is past the failsafe / 1.5B XIDs. Run the P1 lines now (README §3).${R}" ;;
  1) say "${W}! Action needed: tables past autovacuum_freeze_max_age or autovacuum falling behind. Check §4/§5, then run the plan off-peak.${R}" ;;
  0) say "${K}✓ No table is past autovacuum_freeze_max_age and autovacuum is keeping up. WATCH lines are optional off-peak freezes.${R}" ;;
esac
say "${D}  Legend — risk: OK < WATCH (≥75% of freeze_max_age) < HIGH (≥ freeze_max_age, autovacuum should be"
say "  forcing a freeze) < CRITICAL (≥ vacuum_failsafe_age or 1.5B). autovac: BEHIND = dead tuples over the"
say "  trigger and no vacuum for >1 day; NEVER = no vacuum recorded since stats reset; DISABLED = reloption"
say "  autovacuum_enabled=false; TEMP = temp table autovacuum cannot touch.${R}"
exit $WORST
