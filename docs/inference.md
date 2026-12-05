# Inference endpoints and providers

> This text is LLM generated.

The core product should let a caller choose **GitHub Copilot or a generic
inference endpoint**, without requiring a particular broker or Tailscale.
That is the integration target, not a claim that both paths work today.
Provider/API compatibility, authentication and runtime support are separate
from network transport. A tailnet can supply a route; it does not authenticate
an inference request or isolate a credential from the agent.

## Current support

| Path | What this checkout supports |
| --- | --- |
| Generic endpoint with an existing bearer | `token-file` skips broker registration and lifecycle calls. The endpoint must speak the selected agent's API. The bearer is agent-readable; there is no `run` request accounting or revocation. See [configuration](#generic-endpoint-configuration). |
| Broker-managed endpoint | `github-oidc` and `plain` speak the existing broker run API. The reusable workflow defaults to `github-oidc`; the shipped dispatch preflight accepts only that registration mode. See the separate [broker guide](inference-broker.md). |
| Direct provider API key | Refused in runner mode; retained proxy code is not an available hardened path. See [API keys](#a-provider-api-key). |
| GitHub Copilot / GitHub-billed inference | The retained `inference-provider: github` path selects `api-key` and is refused. A secure Copilot integration is a gap, not an instruction to pass a billing token to the agent. See [GitHub billing](#github-billing). |
| Credentialless endpoint-only client | Not implemented by these docs; identity, accounting and off-agent lifecycle work remain open. |

The broker is an existing adapter, not an intrinsic prerequisite of the core
product. Its API, admission and deployment instructions live in
[Inference broker operations](inference-broker.md), including optional Tailscale
transport. The same-UID boundary below applies to every provider and transport.

## Current boundary (5 November 2026)

A provider key on the agent machine can be stolen by prompt-injected code.
The agent and `run` share the runner's UID: a separate process, environment
filtering, Yama or `hidepid=2` is not a demonstrated boundary between them.
Do not put a provider key, MCP credential or OIDC request credential there.
Check and apply run on other machines and never execute agent-produced code.

Standalone `run` delegates host controls, not credentials, when explicitly set
to `[host] isolation = "external"` or when it detects a disposable GitLab
container job. Summaries and hand-back metadata distinguish detection from a
declaration, and `check --run-summary` carries sanitized prose to apply without
trusting it as an attestation. Otherwise, the default is `managed`. The host must provide one job per
runner, a fresh environment, an egress allowlist and no credentials beyond the
run's own; provider keys, MCP and OIDC request credentials remain refused.
No sudo, systemd or second user is required in the container. See
[external host isolation](gitlab.md#explicit-external-host-isolation) for
standalone configuration, detection and the limits of both.

Current broker inference still gives the agent a **run token**, and the workflow
forwards a GitHub read token unless `github-reads: false`. Those credentials
remain a gap against the operator's no-credentials requirement, not proof it is
met. [#2903](https://github.com/cgwalters-forge/agentic-job/issues/2903) is the
acceptance umbrella; [#2999](https://github.com/cgwalters-forge/agentic-job/issues/2999)
owns an endpoint-only client and [#3000](https://github.com/cgwalters-forge/agentic-job/issues/3000)
the fail-closed readiness gate. Neither is supplied by these docs.

The operator chose runner-only execution in
[#2989](https://github.com/cgwalters-forge/agentic-job/issues/2989).
[#2991](https://github.com/cgwalters-forge/agentic-job/pull/2991) removed the
second user. Do not reintroduce one to work around runner-mode refusals. What runner mode refuses is
[listed](interface.md#removed-keys-and-runner-mode-refusals); the
[hardening epic](https://github.com/cgwalters-forge/tracker/issues/1311)
tracks caller migrations and missing deployment proof.

## What `run` does

`[inference] url` requires an explicit `register`; without a URL the other
inference settings are refused. Current modes are:

| Mode | Current runner-mode behavior |
| --- | --- |
| `github-oidc` | Take over a run registered by a **separate job**, using `AGENTIC_JOB_INFERENCE_RUN_TOKEN`. OIDC request credentials in the agent job are refused. |
| `plain` | Register without proof if the broker explicitly admits that mode; it still returns a bearer token, so it is not credentialless inference. |
| `token-file` | Read a bearer from an absolute path; no accounting or revocation by `run`. A request cap is refused. Not an isolation mechanism. |
| `api-key` | Refused by `run --runner-home` and the reusable agent job. |

`run` holds the token in memory and writes it into agent configuration. These
are agent-readable locations, not credential isolation. Legacy token probes do
not run with `--runner-home`. Broker-backed modes have
[accounting and cleanup semantics](inference-broker.md#accounting-and-cleanup),
including failure when the broker no longer knows the run token at finish.
`token-file` has neither lifecycle nor cleanup API.

Runtime endpoint **host:port literals** in hand-backs become `<inference-address>`;
logs and transcripts redact those configured literals too. A URL rendered
without its explicit port does not match: use explicit ports in configuration,
and do not treat this as comprehensive address nondisclosure. The replacement
can break a patch and must be reviewed. Known run tokens, upstream credentials and private keys
still refuse upload. `[inference] allow-base-address-lines` is a legacy no-op.
Read inference addresses from runtime configuration/environment, never copy a
deployment's address into code.

### Long rate-limit waits

`stop-long-retry-after` is off by default and requires `front` or `api-key` to
observe upstream 429 responses. Both are refused in runner mode, so this is
not an available runner-only control. The retained local-proxy implementation
is not an invitation to enable it.

## Generic endpoint configuration

For an already provisioned endpoint, standalone caller TOML can select
registration-free bearer use. This is a configuration fragment, not a full
host/setup recipe:

```toml
[inference]
url = "https://inference.example:443"
register = "token-file"
token-file = "/run/inference/token"
openai-url = "https://inference.example:443/v1"

[limits]
budget = 500 # AIC (hundredths of a dollar): USD 5.00
```

Choose the API route for the selected agent: `openai-url` for opencode,
`anthropic-url` for Claude Code. Without overrides, the routes are `/v1` and
`/anthropic` under `url`; Vibe uses `/mistral/v1/chat/completions` and has no
such route override. An arbitrary API or model is not automatically compatible.
Do not set `inference.provider`: that field belongs to the refused `api-key`
mode, not endpoint protocol selection.

The token file must be absolute; after trimming whitespace its bearer must
contain 16–4096 ASCII letters, digits or `._~+/=-`. `run` reads it and supplies
it to the agent; a provider master key in that file would still be exposed to the
same UID. Use only authority deliberately granted to this run, never a secret
whose isolation is required. This is not a credentialless launch recipe.
Endpoint ownership must supply expiry, revocation and any hard spending cap.

Remove `limits.max-requests`: this mode cannot count requests and refuses that
cap. Keep a budget and timeout, but agent-reported usage is not trusted
endpoint-side accounting. In a reusable-workflow caller the corresponding
inputs are `inference-register: token-file`, `inference-token-file`,
`inference-url` and `max-requests: "0"` with `budget-usd: "5.00"`; provisioning the file
and network route is caller-owned. The shipped dispatch preflight does not
accept this mode. Vibe requires a request cap, so this no-accounting mode is
not a Vibe recipe. No live generic endpoint is verified by this example.

`inference.front = true` remains refused in runner mode: moving an upstream
credential into a same-UID local proxy would not isolate it. Do not use a
local replacement proxy to bypass this boundary.

## Which workflows a broker admits

See [broker admission](inference-broker.md#which-workflows-a-broker-admits)
for the existing adapter's policy and pin requirements. This compatibility
link also serves older caller comments; admission is not a universal endpoint
requirement.

## Prompt caching

`summary.json` reports `cache_ratio` from broker `cache_read` and `input`
tokens, or marks agent-reported figures as such when no broker record exists.
Agent/provider configuration determines cache behavior, not an isolation
control. For opencode models that need encrypted reasoning replay, the
configuration repository can set
`"options": {"include": ["reasoning.encrypted_content"]}`. Generated settings
tests alone do not verify provider caching or real-agent streaming.

## How the default was chosen

The workflow defaults to the existing broker's token-based `github-oidc`
adapter, not tokenless admission. The binary has no default registration mode.
This is current adapter behavior, not a requirement that every future provider
use that broker. Non-GitHub callers need an explicit supported identity contract;
do not substitute a local provider key.

## A provider API key

`register = "api-key"` is refused in runner mode because the agent could read
the provider key from `run`. `check-key` and the retained proxy tests exercise
legacy code, not an available hardened launch path. The reusable workflows
declare `INFERENCE_API_KEY` for compatibility but do not forward it to a job.
Do not compose a second-user caller to enable it.

### On a multi-user guest

Testing Farm/tmt was reported to put a secret on a wrapper command line
([#2993](https://github.com/cgwalters-forge/agentic-job/issues/2993)). The old
stacked-procfs workaround hides **other UIDs**, not same-UID processes or
supervisor memory. Do not mount/remount `/proc` as a credential solution.
[#2994](https://github.com/cgwalters-forge/agentic-job/issues/2994)'s diagnostics
are useful observations, not proof of runner-only isolation. Keep credential
injection outside the agent-readable machine; current TF/GitLab reports used
an older two-user/API-key topology and do not verify this boundary.

## GitHub billing

`inference-provider: github` implies `api-key` and is refused by the runner
workflow. A Copilot-capable token is still a credential that pays for inference.
Do not grant `copilot-requests: write` or pass that token into the agent job.
Externally owned billing and credential injection need a verified integration
that preserves this boundary; a particular broker or private transport is not
the product requirement.
