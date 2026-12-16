#!/usr/bin/env bash
set -euo pipefail

# push.sh — commit, optionally bump version, push, and track GitHub Actions CI
#
# Usage:
#   ./push.sh "commit message"                  # commit + push + track CI
#   ./push.sh "commit message" --version 0.3.0  # also bump Cargo.toml version + tag
#   ./push.sh "commit message" -v patch         # auto-bump: patch|minor|major
#   ./push.sh --status                          # re-check the latest CI run
#   ./push.sh --results                         # regenerate results.tsx from last run

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
CARGO_TOML="$SCRIPT_DIR/rust-mcp/Cargo.toml"
RESULTS_FILE="$SCRIPT_DIR/results.tsx"
REPO="$(cd "$SCRIPT_DIR" && gh repo view --json nameWithOwner -q .nameWithOwner 2>/dev/null || echo "")"

# ── Colors ────────────────────────────────────────────────────────────────────
RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'; CYAN='\033[0;36m'; NC='\033[0m'

info()  { echo -e "${CYAN}[push]${NC} $*"; }
ok()    { echo -e "${GREEN}[push]${NC} $*"; }
warn()  { echo -e "${YELLOW}[push]${NC} $*"; }
err()   { echo -e "${RED}[push]${NC} $*" >&2; }

# ── Helpers ───────────────────────────────────────────────────────────────────
current_version() { grep -m1 '^version' "$CARGO_TOML" | sed 's/.*"\(.*\)"/\1/'; }

bump_version() {
    local cur="$1" kind="$2"
    IFS='.' read -r major minor patch <<< "$cur"
    case "$kind" in
        major) echo "$((major+1)).0.0" ;;
        minor) echo "$major.$((minor+1)).0" ;;
        patch) echo "$major.$minor.$((patch+1))" ;;
        *)     echo "$kind" ;; # literal version like 0.3.0
    esac
}

set_cargo_version() {
    local ver="$1"
    sed -i "s/^version = \".*\"/version = \"$ver\"/" "$CARGO_TOML"
    info "Cargo.toml version set to $ver"
}

# ── Poll a CI run, collect logs, write results.tsx ────────────────────────────
collect_run_results() {
    local run_id="$1"
    info "Collecting results for run $run_id ..."

    local jobs_json
    jobs_json="$(gh run view "$run_id" --json jobs 2>/dev/null || echo '{"jobs":[]}')"

    # Build the results.tsx from the jobs JSON
    generate_results_tsx "$run_id" "$jobs_json"
}

poll_ci() {
    local run_id="$1" max_wait="${2:-1800}" interval=15 elapsed=0
    info "Tracking CI run $run_id (timeout ${max_wait}s, poll every ${interval}s)"
    echo ""

    while [ "$elapsed" -lt "$max_wait" ]; do
        local status conclusion
        status="$(gh run view "$run_id" --json status -q .status 2>/dev/null || echo "unknown")"
        conclusion="$(gh run view "$run_id" --json conclusion -q .conclusion 2>/dev/null || echo "")"

        # Print live status of each job
        local jobs_json
        jobs_json="$(gh run view "$run_id" --json jobs 2>/dev/null || echo '{"jobs":[]}')"
        print_job_status "$jobs_json"

        if [ "$status" = "completed" ]; then
            echo ""
            if [ "$conclusion" = "success" ]; then
                ok "CI passed!"
            else
                err "CI finished with conclusion: $conclusion"
            fi
            collect_run_results "$run_id"
            return 0
        fi

        sleep "$interval"
        elapsed=$((elapsed + interval))
    done

    warn "Timed out after ${max_wait}s — CI still running"
    collect_run_results "$run_id"
    return 1
}

print_job_status() {
    local jobs_json="$1"
    # Clear previous lines (move cursor up)
    local count
    count="$(echo "$jobs_json" | jq '.jobs | length')"

    echo -e "\033[2K\r${CYAN}── CI Status ──${NC}"
    echo "$jobs_json" | jq -r '.jobs[] | "\(.name)|\(.status)|\(.conclusion // "—")"' | while IFS='|' read -r name status conclusion; do
        local icon
        case "$status/$conclusion" in
            completed/success)   icon="${GREEN}pass${NC}" ;;
            completed/failure)   icon="${RED}FAIL${NC}" ;;
            completed/cancelled) icon="${YELLOW}skip${NC}" ;;
            in_progress/*)       icon="${CYAN}....${NC}" ;;
            queued/*)            icon="${YELLOW}wait${NC}" ;;
            *)                   icon="$status" ;;
        esac
        printf "  [%b] %s\n" "$icon" "$name"
    done
    echo ""
}

generate_results_tsx() {
    local run_id="$1" jobs_json="$2"
    local run_url="https://github.com/$REPO/actions/runs/$run_id"
    local timestamp
    timestamp="$(date -u +"%Y-%m-%dT%H:%M:%SZ")"
    local version
    version="$(current_version)"

    # Extract per-job data
    local jobs_data
    jobs_data="$(echo "$jobs_json" | jq -c '[.jobs[] | {
        name: .name,
        status: .status,
        conclusion: (.conclusion // "pending"),
        started: (.startedAt // ""),
        completed: (.completedAt // ""),
        steps: [.steps[]? | {name: .name, status: .status, conclusion: (.conclusion // "pending")}]
    }]')"

    # Fetch failed job logs (only for failed jobs)
    local failed_logs="{}"
    local failed_job_ids
    failed_job_ids="$(echo "$jobs_json" | jq -r '.jobs[] | select(.conclusion == "failure") | "\(.databaseId)|\(.name)"')"

    if [ -n "$failed_job_ids" ]; then
        info "Fetching logs for failed jobs..."
        local logs_obj="{"
        local first=true
        while IFS='|' read -r job_id job_name; do
            [ -z "$job_id" ] && continue
            local log_text
            log_text="$(gh api "repos/$REPO/actions/jobs/$job_id/logs" 2>/dev/null | tail -80 || echo "(logs unavailable)")"
            # Escape for JSON
            log_text="$(echo "$log_text" | jq -Rs .)"
            if [ "$first" = true ]; then first=false; else logs_obj+=","; fi
            logs_obj+="$(printf '"%s": %s' "$job_name" "$log_text")"
        done <<< "$failed_job_ids"
        logs_obj+="}"
        failed_logs="$logs_obj"
    fi

    cat > "$RESULTS_FILE" << 'TSX_HEADER'
import React, { useState } from "react";

type JobStep = { name: string; status: string; conclusion: string };
type Job = {
  name: string;
  status: string;
  conclusion: string;
  started: string;
  completed: string;
  steps: JobStep[];
};
type BuildResult = {
  runId: string;
  runUrl: string;
  repo: string;
  version: string;
  timestamp: string;
  jobs: Job[];
  failedLogs: Record<string, string>;
};

const StatusIcon = ({ conclusion }: { conclusion: string }) => {
  switch (conclusion) {
    case "success":   return <span style={{ color: "#22c55e" }}>PASS</span>;
    case "failure":   return <span style={{ color: "#ef4444" }}>FAIL</span>;
    case "cancelled": return <span style={{ color: "#eab308" }}>SKIP</span>;
    case "skipped":   return <span style={{ color: "#6b7280" }}>SKIP</span>;
    default:          return <span style={{ color: "#3b82f6" }}>....</span>;
  }
};

const Duration = ({ started, completed }: { started: string; completed: string }) => {
  if (!started || !completed) return <span>—</span>;
  const ms = new Date(completed).getTime() - new Date(started).getTime();
  const s = Math.round(ms / 1000);
  return <span>{s < 60 ? `${s}s` : `${Math.floor(s/60)}m${s%60}s`}</span>;
};

export default function BuildResults() {
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const toggle = (name: string) => setExpanded(p => ({ ...p, [name]: !p[name] }));

TSX_HEADER

    # Inject the data
    cat >> "$RESULTS_FILE" << TSX_DATA
  const data: BuildResult = {
    runId: "$run_id",
    runUrl: "$run_url",
    repo: "$REPO",
    version: "$version",
    timestamp: "$timestamp",
    jobs: $jobs_data,
    failedLogs: $failed_logs,
  };
TSX_DATA

    cat >> "$RESULTS_FILE" << 'TSX_BODY'

  const passed = data.jobs.filter(j => j.conclusion === "success").length;
  const failed = data.jobs.filter(j => j.conclusion === "failure").length;
  const total  = data.jobs.length;

  return (
    <div style={{ fontFamily: "monospace", maxWidth: 900, margin: "0 auto", padding: 24 }}>
      <h2>Build Results — mysid v{data.version}</h2>
      <p style={{ color: "#6b7280", fontSize: 13 }}>
        Run <a href={data.runUrl} target="_blank" rel="noreferrer">#{data.runId}</a>
        {" "}on {data.repo} at {new Date(data.timestamp).toLocaleString()}
      </p>

      <div style={{
        display: "flex", gap: 16, marginBottom: 20, padding: "12px 16px",
        background: failed > 0 ? "#fef2f2" : "#f0fdf4",
        border: `1px solid ${failed > 0 ? "#fca5a5" : "#86efac"}`,
        borderRadius: 8,
      }}>
        <span><strong>{passed}</strong> passed</span>
        {failed > 0 && <span style={{ color: "#dc2626" }}><strong>{failed}</strong> failed</span>}
        <span style={{ color: "#6b7280" }}>{total} total</span>
      </div>

      <table style={{ width: "100%", borderCollapse: "collapse" }}>
        <thead>
          <tr style={{ borderBottom: "2px solid #e5e7eb", textAlign: "left" }}>
            <th style={{ padding: "8px 12px" }}>Status</th>
            <th style={{ padding: "8px 12px" }}>Job</th>
            <th style={{ padding: "8px 12px" }}>Duration</th>
          </tr>
        </thead>
        <tbody>
          {data.jobs.map(job => (
            <React.Fragment key={job.name}>
              <tr
                onClick={() => toggle(job.name)}
                style={{ borderBottom: "1px solid #f3f4f6", cursor: "pointer" }}
              >
                <td style={{ padding: "8px 12px" }}><StatusIcon conclusion={job.conclusion} /></td>
                <td style={{ padding: "8px 12px" }}>{job.name}</td>
                <td style={{ padding: "8px 12px" }}>
                  <Duration started={job.started} completed={job.completed} />
                </td>
              </tr>
              {expanded[job.name] && (
                <tr>
                  <td colSpan={3} style={{ padding: "4px 12px 12px 36px" }}>
                    <div style={{ fontSize: 12 }}>
                      {job.steps.map((s, i) => (
                        <div key={i} style={{ padding: "2px 0" }}>
                          <StatusIcon conclusion={s.conclusion} /> {s.name}
                        </div>
                      ))}
                    </div>
                    {data.failedLogs[job.name] && (
                      <pre style={{
                        marginTop: 8, padding: 12, background: "#1e1e1e", color: "#d4d4d4",
                        borderRadius: 6, fontSize: 11, overflow: "auto", maxHeight: 400,
                        whiteSpace: "pre-wrap", wordBreak: "break-all",
                      }}>
                        {data.failedLogs[job.name]}
                      </pre>
                    )}
                  </td>
                </tr>
              )}
            </React.Fragment>
          ))}
        </tbody>
      </table>
    </div>
  );
}
TSX_BODY

    ok "Results written to $RESULTS_FILE"
}

# ── Main ──────────────────────────────────────────────────────────────────────

# --status: re-check last run
if [ "${1:-}" = "--status" ]; then
    run_id="$(gh run list -L1 --json databaseId -q '.[0].databaseId' 2>/dev/null)"
    if [ -z "$run_id" ]; then err "No runs found"; exit 1; fi
    info "Latest run: $run_id"
    poll_ci "$run_id"
    exit $?
fi

# --results: regenerate from last run
if [ "${1:-}" = "--results" ]; then
    run_id="$(gh run list -L1 --json databaseId -q '.[0].databaseId' 2>/dev/null)"
    if [ -z "$run_id" ]; then err "No runs found"; exit 1; fi
    jobs_json="$(gh run view "$run_id" --json jobs)"
    collect_run_results "$run_id"
    exit 0
fi

# Require commit message
MESSAGE="${1:-}"
if [ -z "$MESSAGE" ]; then
    err "Usage: ./push.sh \"commit message\" [--version patch|minor|major|x.y.z]"
    exit 1
fi
shift

# Parse optional flags
VERSION_ARG=""
while [ $# -gt 0 ]; do
    case "$1" in
        -v|--version) VERSION_ARG="$2"; shift 2 ;;
        *) err "Unknown flag: $1"; exit 1 ;;
    esac
done

cd "$SCRIPT_DIR"

# ── Pre-flight ────────────────────────────────────────────────────────────────
if [ -z "$REPO" ]; then
    err "Not a GitHub repo or gh not authenticated"
    exit 1
fi
info "Repo: $REPO"

# Version bump
if [ -n "$VERSION_ARG" ]; then
    OLD_VER="$(current_version)"
    NEW_VER="$(bump_version "$OLD_VER" "$VERSION_ARG")"
    if [ "$OLD_VER" = "$NEW_VER" ]; then
        warn "Version unchanged: $OLD_VER"
    else
        set_cargo_version "$NEW_VER"
        info "Version: $OLD_VER -> $NEW_VER"
    fi
fi

# ── Commit ────────────────────────────────────────────────────────────────────
info "Staging changes..."
git add -A
if git diff --cached --quiet; then
    warn "Nothing to commit"
else
    git commit -m "$MESSAGE"
    ok "Committed: $MESSAGE"
fi

# Tag if version was bumped
if [ -n "$VERSION_ARG" ]; then
    NEW_VER="$(current_version)"
    TAG="v$NEW_VER"
    if git rev-parse "$TAG" >/dev/null 2>&1; then
        warn "Tag $TAG already exists, skipping"
    else
        git tag "$TAG"
        info "Tagged $TAG"
    fi
fi

# ── Push ──────────────────────────────────────────────────────────────────────
BRANCH="$(git branch --show-current)"
info "Pushing $BRANCH to origin..."
git push origin "$BRANCH" --tags 2>&1

ok "Pushed. Waiting for CI to start..."
sleep 5

# ── Find the triggered run ───────────────────────────────────────────────────
RUN_ID=""
for attempt in 1 2 3 4 5; do
    RUN_ID="$(gh run list -b "$BRANCH" -L1 --json databaseId,createdAt -q '.[0].databaseId' 2>/dev/null || echo "")"
    if [ -n "$RUN_ID" ]; then break; fi
    info "Waiting for CI run to appear (attempt $attempt)..."
    sleep 5
done

if [ -z "$RUN_ID" ]; then
    warn "Could not find a CI run. Check https://github.com/$REPO/actions"
    exit 0
fi

info "CI run started: https://github.com/$REPO/actions/runs/$RUN_ID"
echo ""

# ── Poll and generate results ────────────────────────────────────────────────
poll_ci "$RUN_ID" 1800
