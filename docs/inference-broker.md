# Inference broker operations

> This text is LLM generated.

This guide is for operators choosing the existing
[praxis-credential-broker](https://github.com/cgwalters-bot/praxis-credential-broker)
adapter. It owns that adapter's registration, admission, accounting and
deployment instructions. Start with the provider-neutral
[inference support matrix and security boundary](inference.md): a broker and
Tailscale are not intrinsic core product prerequisites, and this guide does not
implement the missing secure Copilot or credentialless endpoint integration.

## What a broker provides

The existing client speaks the broker's token-based API. Runtime configuration
supplies its root URL (`inference-url`), not a hard-coded deployment address.
Default agent routes are `/anthropic` (Claude Code), `/v1` (opencode) and
`/mistral/v1/chat/completions` (Vibe). `anthropic-url` and `openai-url` can
select the first two routes, not Vibe's.

`POST /v1/runs` returns 201 with a token and usage record. `GET` and `DELETE
/v1/runs/self` read usage and end the run. Broker policy owns admission, caps,
expiry and provider credential injection. Reachability is not authentication.
An approved credentialless identity/lifecycle contract is future work in
[broker#60](https://github.com/cgwalters-bot/praxis-credential-broker/issues/60).
Source-address binding is research, not an approved or verified deployment.
It needs authenticated per-job identity, preserved peers, refusal of shared or
rewritten identities, bounded accounting, expiry and trusted off-agent revocation.
Moving the lifecycle token into same-UID `run` memory would not meet that goal.

## Registration and handover

The reusable workflow defaults to `github-oidc`. Its separate `register` job has
`id-token: write`; the agent job has none. The check call also grants OIDC for
its separate detector job; see the [full permission inventory](workflow.md).
`agentic-job register` emits a job output passed to `agent.yml` as the secret
`INFERENCE_RUN_TOKEN`. Debug logging can disclose job outputs, so registration
refuses debug mode. If the agent never takes over, the broker must expire the
run; rerun all jobs, not only the agent job with an ended token
([workflow](workflow.md#the-run-token)).

### Registering without proof

`plain` sends `POST /v1/runs` with no Authorization or body and `x-run-id:
NAME`, up to 128 letters, digits, `.`, `_` and `-`. Broker `unproven` admission
is absent by default. Without it, registration fails with 401. Names remain
taken until a day after expiry; a 409 is not retried. Ambiguous retry responses
can leave a registration whose token was never received; expiry owns cleanup.

An agent able to reach this registration route can register another run and
reset its per-run cap. Broker-wide quotas and job timeout are the remaining
bounds. `plain` is not the future credentialless identity contract, and the
refused `front` mode must not be revived to paper over this gap.

## Accounting and cleanup

`GET /v1/runs/self` supplies the request count (`requests` plus `unmetered`)
every five seconds. Six failed polls make accounting unavailable; a run with
`max-requests` stops. Each poll has a 30-second timeout plus the five-second
wait: detection is bounded by 210 seconds plus scheduling delay. This is not a
broker-side hard spending cap.

Registration and cleanup make up to four attempts for unanswered requests, 429
and 5xx, three seconds apart. A 404 is a failure, not a tokenless broker. HTTP
clients ignore the job's `HTTP_PROXY` and follow no redirects. `identity-proxy`,
where used by trusted registration, is CONNECT-only for an HTTPS identity
request, not an inference forwarder.

At finish `run` sends `DELETE /v1/runs/self`. A 401 means the broker lost or
revoked the run: even an apparently successful turn fails (exit 1, or partial
exit 3 when retaining a change), classified `inference_unreachable`. Failure
to end a still-live run leaves nothing to upload. `token-file` has no cleanup
API. Same-UID interference can stop cleanup; expiry must not rely on `run` alone.

## Which workflows a broker admits

The existing broker's token policy supports `called_workflows` (the reusable
workflow ref/commit and caller repository IDs) and `any_workflow` (repository
or owner scope). Pins and admitted workflow commits must move together.
An agent job composed in the caller's own file does not have the reusable
workflow's `job_workflow_ref`; its **separate registration job** needs admission.
Repository-wide admission is broader than admitting one workflow and remains
an operator decision ([tracker#452](https://github.com/cgwalters-forge/tracker/issues/452)).
Do not grant OIDC to the agent job to make admission succeed.

The operator must enable a `called_workflows` policy entry for
`cgwalters-forge/agentic-job/.github/workflows/agentic-job.yml`, the exact commit
pinned by the caller (`job_workflow_sha`), and the calling repository's numeric
ID (not just its name). If detection is enabled, `check.yml` needs its own entry
at the same SHA and caller repository ID. Update applicable entries whenever
the pin changes. A composed caller needs admission for its own registering
workflow instead. Operator settings and their tradeoffs are also described in
[tracker#405](https://github.com/cgwalters-forge/tracker/issues/405#issuecomment-6030469435).

## Deployment checklist

For the current broker-backed reusable-workflow path, ask the inference and
network operator for the following before replacing `agent: fake`:

- **URL and audience:** set repository variables `INFERENCE_URL` and
  `INFERENCE_AUDIENCE`, and pass them as `inference-url` and
  `inference-audience`. These are addresses/identity names, not secrets.
  Keep `inference-register: github-oidc`: no repository secret or provider
  API key is needed for inference in this mode. The agent still receives a
  bearer run token; this is not credentialless inference.
- **Admission:** configure the [exact workflow pins and repository IDs](#which-workflows-a-broker-admits).
- **Routes:** both register and agent jobs must reach the endpoint. Register
  alone holds OIDC request credentials; the agent job must join without them.
  Check's separate [optional detector](workflow.md#optional-threat-detection)
  registers its own run when `AGENTIC_JOB_DETECT_MODEL` is set, from a hosted
  runner that also needs a route. Reachability does not establish admission.
- **Limits and lifecycle:** agree on models, request/cost/time caps, expiry and
  trusted off-agent revocation. Follow the core
  [agent setup and limits checklist](workflow.md#real-agent-checklist).

The policy job validates effective configuration, including overrides, before
starting the agent machine. After caller steps, the agent job's `Check
inference proxy reachability` step makes a TCP connection to the effective URL
as the runner user, before secure-host. It sends no credentials and proves only
reachability, not admission or model availability. Failure names the missing
route rather than blaming sandbox rules.

### Broker-backed caller example

This example uses a disposable self-hosted runner with an existing route to
the broker. It is not the provider-neutral core setup requirement. Inputs are
declared in the [reusable workflow](../.github/workflows/agentic-job.yml).

```yaml
jobs:
  run:
    uses: cgwalters-forge/agentic-job/.github/workflows/agentic-job.yml@v0.6.16
    permissions:
      contents: read
      issues: read
      pull-requests: read
      actions: read
      id-token: write
    secrets:
      SAFE_OUTPUTS_PAT: ${{ secrets.SAFE_OUTPUTS_PAT }}
    with:
      id: ${{ inputs.item }}
      task: ${{ inputs.task }}
      repo: ${{ inputs.repo }}
      allow: .github/agentic-job/allow.toml
      config: .github/agentic-job/runner.toml
      agent: claude
      agent-runner: '["self-hosted", "my-label"]'
      inference-url: ${{ vars.INFERENCE_URL }}
      inference-audience: ${{ vars.INFERENCE_AUDIENCE }}
      apply-environment: agent-apply
      apply-partial: true
```

`runner.toml` belongs to the caller: adjust the [generic hosted config](examples/hosted.toml)
for that image's sockets and run the sandbox checks. The release tag pins its
attested, source-bound binary. Never pass `secrets: inherit`.
If coming from [Getting started](try-it.md#2-choose-inference), adapt its
comment-only dispatch instead: this example reads `inputs.repo`, while that
caller targets `github.repository`. Inference does not need `apply-partial`.

## Connectivity and optional private transport

HTTP/HTTPS endpoint configuration is independent of Tailscale. Use a route
appropriate to the deployment; a private broker is only one choice. The
shipped dispatch calls the complete reusable workflow, which has no network-join
inputs. Hosted Ubuntu alone cannot reach a private broker. Choose disposable
network-reachable runners or adapt the caller to the
[composed form](workflow.md#the-pieces-and-an-agent-job-of-your-own), keeping
policy, register, agent, check and apply boundaries. See
[runner requirements](workflow.md#what-a-caller-provides).

Join in register and before host lockdown in the agent job, as the
[compose example](../.github/workflows/example-compose.yml) marks. Pin the join
action by commit and leave no network credential readable by the agent.
The agent job must not hold an OIDC request credential or long-lived secret.
For example, `review.yml`'s [network step](review.md#configuration) mints a
single-use join key in register and passes it as a secret to the agent job.
The join action and credential provisioning are caller-owned, not a built-in
vendor integration.

For runner network enforcement, enable `egress.write-policy`: without it, the
runner is not held to the proxy allowlist. Its Actions-service write exceptions
mean even this is not private-source confinement. The egress proxy itself
refuses private, loopback and tailnet destinations; an allowed direct route
is a separate network control, not inference authentication.

### Tailscale endpoint routing

For an HTTP(S) inference URL whose IPv4 literal is in 100.64.0.0/10,
`agentic-job config` defaults `[egress] direct` to that URL so the run token
never crosses the egress proxy. An explicit `direct` list (even empty), or
`--list egress.direct=...`, takes precedence. Other addresses are not added
automatically. The agent job refuses a tailnet address missing from that list
before sandbox setup, since the agent could not reach it.

A `github-oidc` broker can instead use a tailnet name, which the policy job,
off the tailnet, records as given. A caller-owned network step that resolves
the name before `prepare` can pass `inference-address`: a tailnet IPv4 address
replacing only the URL host, retaining scheme, port and path. `egress.direct`
then opens it as above. `prepare` refuses this for another registration mode,
an already literal URL, HTTPS (whose certificate would not name the address),
or alongside `anthropic-url` or `openai-url`.

The run's `summary.json` records `inference_address`, beside the policy's URL
in its upload. Registration and the token go to whichever tailnet node has
that address; nothing but the range binds it to the name. Accept it only from
your trusted resolving step, never item/event text. Without it, an unresolvable
name fails the pre-setup reachability check. `agentic-job.yml`'s own register
and agent jobs accept no address: their URL must be reachable as given.
Join without tailnet DNS; sandbox setup refuses a tailnet resolver.

### Migrating from the Tailscale inputs

`tailscale-oauth-client-id`, `tailscale-audience` and `tailscale-tags` are gone,
as is the workflow's own `tailscale/github-action` step. A caller that used
them now writes a composed agent job, joining in register and before
secure-host in the agent job. A caller that set none changes nothing.
Use a commit-pinned action of your choosing; the agent join must need no
identity token or long-lived secret. A copy of `agentic-job.yml` solely for a
join step is no longer needed, nor a variable replacing `job.workflow_*`:
policy's `source-repository` and `source-sha` outputs identify the source.

The composed caller registers in its own job, not the agent job. Its
registration identity no longer names `agentic-job.yml` as `job_workflow_ref`,
so an admission entry for that file no longer matches. Admit the registering
workflow instead; never grant OIDC to the agent job to fix admission.
