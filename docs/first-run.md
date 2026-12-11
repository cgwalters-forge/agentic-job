# First run without writes

> This text is LLM generated.

Run the whole pipeline once on your GitHub repository: policy, a scripted
agent, check and a staged apply that writes nothing. It needs no model, no
inference broker, no self-hosted runner and no publishing token.

**You need:** a GitHub repository where you can push to the default branch
and run workflows, an open issue in it, the [GitHub CLI](https://cli.github.com/)
signed in to it, and `jq`. The shipped GitHub policy refuses
[private repositories](private-repositories.md). **Time:** about 15 minutes,
most of it waiting for the run.

## Add the bounds

Create `.github/agentic-job/allow.toml`, replacing `OWNER/REPO` with your
repository. If your default branch isn't `main`, change `bases` and add
`base: YOUR_DEFAULT_BRANCH` under `with:` in the workflow below.

```toml
hosts = ["github.com"]
repos = ["OWNER/REPO"]
bases = ["main"]
max_outputs = 3
max_patch_bytes = 1048576
max_patch_files = 50

[github.outputs]
create_pull_request = { max = 1 }
noop = { max = 1 }
```

## Add the workflow

Create `.github/workflows/agent.yml`. Replace `COMMIT` with the
[full commit](workflow.md#versions-to-pin) of an agentic-job release you
reviewed.

```yaml
name: agent
on:
  workflow_dispatch:
    inputs:
      issue: { type: string, required: true }
      task: { type: string, required: true }
permissions: {}
concurrency:
  group: agent-${{ github.workflow }}
jobs:
  run:
    uses: cgwalters-forge/agentic-job/.github/workflows/agentic-job.yml@COMMIT
    permissions:
      contents: read
      issues: read
      pull-requests: read
      actions: read
      id-token: write
    with:
      id: ${{ github.run_id }}
      issue: ${{ inputs.issue }}
      task: ${{ inputs.task }}
      repo: ${{ github.repository }}
      outputs: create_pull_request,noop
      allow: .github/agentic-job/allow.toml
      config: .agentic-job-source/docs/examples/hosted.toml
      agent: fake
      max-requests: "0"
      apply-environment: agent-dry-run
      apply-staged: true
```

`agent: fake` is a scripted agent that ignores the task, and `apply-staged`
makes the apply job [show what it would do](workflow.md#trying-a-caller-without-writes)
instead of doing it. The call passes no secrets. GitHub creates the
`agent-dry-run` environment on first use; leave it without secrets. Policy
admits `create_pull_request` only to a call that names an environment.

## Dispatch it

Commit both files to your default branch, then run this from your checkout
with the open issue's number:

```sh
gh workflow run agent.yml -f issue=1 -f task='Say hello'
```

## Check the result

Once the run shows up under **Actions → agent**, wait for it and download
its `applied` artifact:

```sh
run=$(gh run list --workflow agent.yml --event workflow_dispatch --limit 1 --json databaseId --jq '.[0].databaseId')
gh run watch "$run"
gh run download "$run" --name applied
jq '{staged, made}' applied.json
```

Expect a staged apply that made nothing:

```json
{
  "staged": true,
  "made": []
}
```

The `run / apply` job's summary lists the outputs check accepted. See
[what a run leaves](workflow.md#what-a-run-leaves) for the other artifacts.

## Next

To have a model work on the issue and open a draft pull request, follow the
[GitHub Quickstart](quickstart.md#github). It adds isolated runners, an
inference broker and a publishing token to this workflow.
