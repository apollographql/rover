# Spec: Schema proposals in Rover

- **PRD:** [prd.md](./prd.md)

## 1. Purpose and scope

This spec defines the observable contract for working with GraphOS schema proposals from Rover: listing and describing proposals, creating them, saving revisions from local schema files, changing their status, title, and description, managing reviewers, reviewing, and reporting which proposals a publish implemented. It covers PRD goals 1–9 and every agent requirement in PRD §5. Comments (PRD §7, "Later, if wanted") are out of scope.

It describes what Rover must do under which conditions and the exact user-facing surface involved: commands, arguments, options, message text, JSON fields, exit codes, and error classes. It does not describe how any of it is built.

Two things are deliberately outside it:

- **Authorization** is the Platform API's. Rover never decides whether a caller may create, edit, review, or change the status of a proposal. It reports the server's decision consistently (§3.14). The one exception is the guards Rover adds on top of a review (§3.11), which only ever make Rover refuse something GraphOS would have allowed, never the reverse.
- **Credential resolution** is unchanged. Proposal commands authenticate the same way every other Platform API command does.

Parts of this contract depend on answers the PRD lists as open (PRD §9). The contract is written so it holds whichever way they're answered; §3.16 states what a release does while one is open, and §7 lists what remains.

Requirements are tagged with the PRD goal or §5 requirement they realize, e.g. `(G3)` or `(§5.4)`.

## 2. Terminology

- **Proposal**: a GraphOS schema proposal. Identified by its **proposal ID**, the `p-` prefixed value shown in the proposal's Studio URL (for example `p-101`) and already accepted by `rover subgraph fetch <GRAPH_ID>@<PROPOSAL_ID>`.
- **Proposal reference**: `<GRAPH_ID>@<PROPOSAL_ID>`, for example `inventory@p-101`. Every command that acts on one proposal takes this as its first positional argument.
- **Source variant**: the variant a proposal was created from, and the variant whose publishes implement it.
- **Revision**: one saved state of a proposal's subgraph schemas. Identified by its **revision ID**. The **latest revision** is the most recent one.
- **Base revision**: the revision a caller read before acting, named explicitly on a write so Rover can detect that it's no longer the latest.
- **Checks**: the composition and schema checks GraphOS runs on a revision after it's saved. Their **check state** is exactly one of `passed`, `failed`, `pending` (still running), or `not_run` (GraphOS reports no check for the revision). Each individual **check task** also has a state, one of `passed`, `failed`, `pending`, or `blocked` (a task it depends on failed).
- **Status**: one of `draft`, `open`, `approved`, `closed`, `implemented`. A **settable status** is one a client may request: `draft`, `open`, `closed`. GraphOS alone sets `approved` and `implemented`.
- **Decision**: a review's outcome, `approved` or `not_approved`.
- **Creation key**: a caller-chosen string that identifies a proposal across retries of `create` (§3.5).
- **User credential**: a credential that belongs to a person — a personal API key, or a `rover auth login` grant. A graph API key is not one.

---

## 3. Functional requirements

### 3.1 Command surface (G7, §5.5)

- **FR1**: The noun is `proposal`. Rover must provide these commands:

  | Command | Reads or writes |
  |---|---|
  | `rover proposal list <GRAPH_ID>` | reads |
  | `rover proposal describe <PROPOSAL_REF>` | reads |
  | `rover proposal diff <PROPOSAL_REF>` | reads |
  | `rover proposal create <GRAPH_REF>` | writes |
  | `rover proposal revise <PROPOSAL_REF>` | writes |
  | `rover proposal sync <PROPOSAL_REF>` | writes |
  | `rover proposal edit <PROPOSAL_REF>` | writes |
  | `rover proposal set-status <PROPOSAL_REF> <STATUS>` | writes |
  | `rover proposal update-reviewers <PROPOSAL_REF>` | writes |
  | `rover proposal review <PROPOSAL_REF>` | writes |

- **FR2**: `list`, `describe`, and `diff` must make no change to any proposal, review, reviewer list, or status, and must have no side effect visible to anyone else.
- **FR3**: Each write command performs one kind of change. Creating a proposal includes saving its first revision, because a proposal never exists without changes. A sync's resolved schemas are part of the merge it saves, not a separate change. Approving and rejecting are reachable only through `review`. No other command records a review.
- **FR4**: Every command accepts the same authentication, profile, and output options as other Platform API commands, and `--format json`. Files follow Rover's existing conventions:
  - **Output:** every command writes its output, text or JSON, to stdout, or to the file named by the global `--output <PATH>` option. With `--output`, stdout stays empty and stderr gets Rover's usual confirmation line. No proposal command has its own output-file option.
  - **Input:** every option that reads a file takes a path, or `-` to read stdin, as `rover subgraph publish --schema` and `rover supergraph compose --config` do. At most one option in an invocation may read stdin; passing `-` to two is a usage error. An unreadable input file is a usage error, reported before any request.
- **FR5**: `<GRAPH_REF>` in `create` is `<GRAPH_ID>@<VARIANT>` and names the source variant. If the variant is omitted, Rover uses `current`, as it does for every other graph reference.
- **FR6**: A `<PROPOSAL_REF>` whose part after `@` doesn't start with `p-` is a usage error, rejected before any request, with this text:

  > `inventory@current` isn't a proposal reference. Pass the proposal's ID, for example `inventory@p-101`. Run `rover proposal list inventory` to find it.

### 3.2 Listing proposals (G1, §5.7)

- **FR7**: `rover proposal list <GRAPH_ID>` must accept:
  - `--status <STATUS>`, repeatable, any of the five statuses;
  - `--source-variant <VARIANT>`, repeatable;
  - `--subgraph <NAME>`, repeatable, matching proposals that change that subgraph;
  - `--limit <N>`, default 25;
  - `--offset <N>`, default 0.

  Values within one option are combined with OR, different options with AND. With no `--status`, every status is listed.
- **FR8**: Proposals are reported most recently created first. Each entry carries: proposal ID, title, status, source variant, author, created and updated times, latest revision ID, the latest revision's check state, and the Studio link.
- **FR9**: The list reports one page. `total_count` is the number of proposals matching the filters, or `null` when filters are given and GraphOS reports only the graph's total. `next_offset` is the offset of the next page, or `null` when this page has fewer than `--limit` proposals. Text output ends with this line when more remain:

  > Showing 25 of 112 proposals. Pass `--offset 25` for more.

  When `total_count` is `null`, the line reads:

  > Showing 25 proposals. Pass `--offset 25` for more.

- **FR10**: With no matching proposals, text output says so and the command exits 0:

  > Graph `inventory` has no proposals matching these filters.

- **FR11**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "graph_id": "inventory",
      "proposals": [
        {
          "proposal_id": "p-101",
          "title": "Add Product.weight",
          "status": "open",
          "source_variant": "current",
          "author": { "id": "user-123", "name": "Grace Hopper" },
          "created_at": "2026-11-30T10:00:00Z",
          "updated_at": "2026-12-01T09:12:00Z",
          "latest_revision_id": "rev-9f…",
          "check_state": "passed",
          "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home"
        }
      ],
      "total_count": 112,
      "next_offset": 25,
      "success": true
    },
    "error": null
  }
  ```

  `author` is `null` when GraphOS doesn't report one (for example, the author left the organization).

### 3.3 Describing a proposal (G1, G6, §5.7)

- **FR12**: `rover proposal describe <PROPOSAL_REF>` must report: proposal ID, title, description, status, source variant, author, created and updated times, Studio link, whether the source variant has changed since the proposal was created, the latest revision, the requested reviewers (FR17), the reviews, and implementation.
- **FR13**: The latest revision is reported with its ID, summary, author, creation time, the subgraphs it changes, its check state and, per check task, the task's name and state, its composition result, its launch's ID and state, and its schema changes.
- **FR14**: Schema changes are reported as a list of individual changes to the proposal's API schema relative to its source variant, as the revision's operations check reports them — each with a change code, a severity (`failure` or `notice`), and a one-line description — not as full schemas. Changes aren't attributed to subgraphs, because GraphOS computes them on the composed schema. `changes` is `null` until the operations check has completed, and when it didn't run. At most 100 are reported by default; `--max-changes <N>` raises or lowers that. When changes are omitted, `changes_truncated` is `true` and text output ends with:

  > Showing 100 of 342 changes. Pass `--max-changes 342` for all of them, or run `rover subgraph fetch inventory@p-101 --name <SUBGRAPH>` for a full schema.

- **FR15**: `source_variant_changed` is `true` or `false` for a proposal created on or after 2024-11-15, and `null` for one created before, because GraphOS doesn't track it for those. Text output renders `null` as `Unknown (proposal predates upstream-change tracking)`, never as `No`. When it's `true`, text output adds:

  > The source variant has changed since this proposal was created. Run `rover proposal sync inventory@p-101 --base-revision rev-9f…` to bring the changes in before saving another revision.

  Until `sync` ships (FR102), the message instead says to pull the changes in GraphOS Studio.

- **FR16**: Each review is reported with its reviewer, decision, the revision ID it was given against (`null` when GraphOS no longer reports it), whether it's for the latest revision (`false` when the revision ID is `null`), whether GraphOS has dismissed it, its comment if any, and its time.
- **FR17**: Each requested reviewer is reported with their ID, name, and whether they've reviewed the latest revision. Requested reviewers include the graph's default reviewers that GraphOS assigned when the proposal was opened. A requested reviewer who hasn't reviewed is reported with `reviewed_latest_revision: false`, so a caller can see who still needs to review.
- **FR18**: Implementation is reported as `implementation.state` — `none`, `partial`, or `full` — and a list of implemented changes, each with its subgraph, its diff type (lowercased, for example `add_field`), the schema coordinate or value it applies to, and the launch ID that implemented it, for example `{ "subgraph": "products", "type": "add_field", "coordinate": "Product.weight", "launch_id": "l-80…" }`. These use a different shape from `latest_revision.changes` because GraphOS reports them differently. This ships with `describe` in its first release (PRD §7), so implementation is never missing from `describe`'s output in any release. The only field `describe` may gain after its first release is `requested_reviewers` (FR101), and only as an addition.
- **FR19**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "graph_id": "inventory",
      "title": "Add Product.weight",
      "description": "…",
      "status": "open",
      "source_variant": "current",
      "author": { "id": "user-123", "name": "Grace Hopper" },
      "created_at": "2026-11-30T10:00:00Z",
      "updated_at": "2026-12-01T09:12:00Z",
      "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home",
      "source_variant_changed": false,
      "latest_revision": {
        "revision_id": "rev-9f…",
        "summary": "Add weight in grams",
        "author": { "id": "user-123", "name": "Grace Hopper" },
        "created_at": "2026-12-01T09:12:00Z",
        "subgraphs": ["products"],
        "composition": { "succeeded": true, "errors": [] },
        "launch": { "launch_id": "l-77…", "state": "completed" },
        "check_state": "passed",
        "checks": [
          { "task": "composition", "state": "passed" },
          { "task": "operations", "state": "passed" },
          { "task": "lint", "state": "passed" }
        ],
        "changes": [
          { "code": "FIELD_ADDED", "severity": "notice", "description": "Field `weight` was added to object type `Product`" }
        ],
        "changes_truncated": false
      },
      "requested_reviewers": [
        { "id": "user-456", "name": "Ada Lovelace", "reviewed_latest_revision": true }
      ],
      "reviews": [
        {
          "reviewer": { "id": "user-456", "name": "Ada Lovelace" },
          "decision": "approved",
          "revision_id": "rev-9f…",
          "is_latest_revision": true,
          "dismissed": false,
          "comment": "Looks good",
          "created_at": "2026-12-01T10:00:00Z"
        }
      ],
      "implementation": { "state": "none", "changes": [] },
      "success": true
    },
    "error": null
  }
  ```

  `checks[].task` is one of `composition`, `operations`, `lint`, `proposals`, `filter`, `downstream`, or `custom`. A task type that Rover doesn't recognize is reported as `other` with its state rather than dropped, so `check_state` and `checks` never disagree. `checks[].state` is a check-task state from §2. `launch.state` is one of `initiated`, `completed`, `failed`, or `superseded`. `launch` is `null` when the revision has no launch; `composition` is `null` while the launch is pending.

### 3.4 Diffing a proposal (G3, §5.7)

- **FR20**: `rover proposal diff <PROPOSAL_REF>` must print, for each subgraph the proposal changes, a unified diff from the source variant's current schema for that subgraph to the proposal's. `--subgraph <NAME>`, repeatable, limits the diff to those subgraphs. `--context <N>` sets the number of context lines, default 3.
- **FR21**: Text output is only the patch, written to stdout, or to the file named by Rover's global `--output <PATH>` option, as every other command's output is. It takes this form:

  ```
  --- a/products.graphql
  +++ b/products.graphql
  @@ -12,6 +12,7 @@ type Product @key(fields: "id") {
  ```

  The patch is in the standard unified diff format, with one leading path component (`a/`, `b/`) to strip. An added subgraph is diffed from `/dev/null` and a removed one to `/dev/null`. It must apply with standard patch tooling in a directory holding each subgraph's schema as `<NAME>.graphql`. Everything else goes to stderr, so the output is always a valid patch, and it never contains color codes outside an interactive terminal.
- **FR22**: The base is the source variant as it is now, not as it was when the proposal branched. When `source_variant_changed` (FR15) is `true` or `null`, Rover must warn on stderr:

  > The source variant has changed since this proposal was created, or Rover can't tell whether it has. This diff includes those changes, shown as if the proposal had reverted them. Run `rover proposal sync` first for a diff of only the proposal's changes.

- **FR23**: The diff reflects exactly one revision, reported as `revision_id`. If a new revision is saved while Rover is reading, Rover reads again once. If the latest revision changes again, Rover fails with the concurrent-revision error and prints no patch. A caller who reviews a diff can then pass its `revision_id` to `review --revision`, knowing it's the revision they read.
- **FR24**: A routing-URL change isn't part of the patch. Text output reports it on stderr:

  > `products` routing URL: `https://old…` → `https://new…`

- **FR25**: When the proposal changes nothing in the subgraphs being diffed, stdout is empty, stderr says so, and the command exits 0:

  > `inventory@p-101` (revision `rev-9f…`) doesn't change `products`.

  A `--subgraph` that's in neither the proposal nor the source variant fails with the subgraph-not-found error (§3.14) and prints no patch.
- **FR26**: `diff` prints full patches with no cap. It's the explicit request for full content, the way `rover subgraph fetch` is. Its help text says so and suggests `--subgraph` to narrow the output, and `describe` stays the summary (FR14).
- **FR27**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "graph_id": "inventory",
      "source_variant": "current",
      "revision_id": "rev-9f…",
      "base": "source_variant_current",
      "source_variant_changed": false,
      "subgraphs": [
        {
          "name": "products",
          "change": "modified",
          "patch": "--- a/products.graphql\n+++ b/products.graphql\n@@ …",
          "routing_url": null
        }
      ],
      "warnings": [],
      "success": true
    },
    "error": null
  }
  ```

  `change` is `modified`, `added`, `removed`, or `unchanged`. `unchanged` appears only for subgraphs named with `--subgraph`. `routing_url` is `{ "from": …, "to": … }` when the URL changed, otherwise `null`. `base` is always `source_variant_current` in this spec. The field exists so a later release can diff against the branch point without changing the shape. With `--format json --output <PATH>`, this payload is written to the file, as for any other command.

### 3.5 Creating a proposal (G2, §5.4)

- **FR28**: `rover proposal create <GRAPH_REF> --title <TITLE>` must create a draft proposal from the source variant, save the given subgraph schemas as its first revision, and report the proposal's ID, status, and Studio link along with the revision's outcome. `--title` is required. The subgraphs to save are required, in the same two forms `revise` takes (FR38): `--name`/`--schema`/`--routing-url` for one subgraph, or `--config` with optional `--subgraph` for several. FR39's eligibility rules and FR40's usage errors apply. There's no base revision to name. `--summary <TEXT>` is optional and defaults to the title.
- **FR29**: `--description <TEXT>` is optional. The description is human text explaining the proposal to reviewers, shown in Studio. Rover doesn't parse it, and it doesn't change any schema. The only input `create` reads from stdin is a schema or config (`--schema -` or `--config -`, FR4).
- **FR30**: **Nothing to propose.** Before creating anything, Rover must compare the subgraphs being saved with the source variant. If every one already matches in schema and routing URL, Rover creates no proposal and fails with the subgraph-input-doesn't-apply error, reason `no_changes` (§3.14):

  > Nothing to propose: `products` already matches `inventory@current`. No proposal was created.

- **FR31**: `--key <KEY>` is optional and makes `create` safe to retry. With it, Rover must first look for a proposal on the same graph, from the same source variant, in status `draft`, `open`, or `approved`, that carries the same creation key. If exactly one exists, Rover doesn't create another. It saves the given subgraphs to that proposal by FR41's no-op rule against its latest revision: if they already match, nothing is saved; if they don't, they're saved as a new revision. Either way it reports `created: false`, and FR30 doesn't apply. If none exists, Rover creates one carrying the key. If more than one exists, Rover fails with the proposal-lookup error, reason `ambiguous_key` (§3.14), listing their IDs and creates nothing.
- **FR32**: A creation key is carried as the last line of the proposal's description, in this exact form, visible to anyone who reads the description:

  ```
  Rover-Key: <KEY>
  ```

  A key is 1–200 characters with no line breaks; anything else is a usage error. Rover matches a key only when it appears in this form on the description's last line. The key line counts toward GraphOS's 10,000-character limit on descriptions. A description plus its key line over that limit is a usage error, reported before any request.
- **FR33**: Without `--key`, `create` always creates a new proposal. Its help text must say so and name `--key` as the way to make retries safe, suggesting the pull request URL as a key for CI.
- **FR34**: A new proposal starts in `draft`, and `create` doesn't open it for feedback. Opening is a separate, visible step (§3.9).
- **FR35**: **Partial failure.** Creating the proposal and saving its first revision are two separate changes in GraphOS. If the proposal is created but the save fails, the command exits 1 with the save's error. The output still carries `proposal_id`, `created: true`, `saved: false`, and the proposal's latest revision ID, and the error says how to finish:

  > Created `inventory@p-101`, but saving its first revision failed: <GraphOS's message>. Run `rover proposal revise inventory@p-101 --base-revision rev-1a… …` with the same subgraphs to finish, or re-run this command if you passed `--key`.

  With `--key`, re-running finishes the job by FR31.
- **FR36**: The first revision is saved, waited on, and reported like any other: FR45's git context, FR46's waiting with `--no-wait` and `--wait-timeout-seconds`, FR47's exit codes, and FR48's side effects all apply to `create`. A no-op under FR31 follows FR47 as FR41's no-op does.
- **FR37**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "graph_id": "inventory",
      "source_variant": "current",
      "title": "Add Product.weight",
      "status": "draft",
      "key": "https://github.com/acme/inventory/pull/42",
      "created": true,
      "saved": true,
      "revision_id": "rev-1a…",
      "subgraphs": ["products"],
      "skipped_subgraphs": [],
      "composition": { "succeeded": true, "errors": [] },
      "launch": { "launch_id": "l-77…", "state": "completed" },
      "check_state": "passed",
      "checks": [],
      "waited_seconds": 240,
      "side_effects": ["proposal_variant_updated"],
      "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home",
      "success": true
    },
    "error": null
  }
  ```

  `key` is `null` when `--key` wasn't given. `revision_id` is the proposal's latest revision: the one just saved, or, when nothing was saved, the latest revision Rover read. A later `revise` names it as its base revision. The save fields have FR49's shapes and meanings.

### 3.6 Saving a revision (G3, §5.3, §5.4, §5.6, §5.8)

- **FR38**: `rover proposal revise <PROPOSAL_REF>` must save one or more local subgraph schemas to the proposal as a new revision. It requires:
  - `--base-revision <REVISION_ID>`: the revision the caller read and is replacing;
  - `--summary <TEXT>`: the revision summary shown in Studio;
  - and the subgraphs to save, in exactly one of two forms:
    - **One subgraph:** `--name <SUBGRAPH>` and `--schema <PATH>`, with optional `--routing-url <URL>`, taken exactly as `rover subgraph publish` takes them. `--schema` takes a path or `-` for stdin (FR4).
    - **Several subgraphs:** `--config <SUPERGRAPH_CONFIG>`, a supergraph config file read exactly as `rover supergraph compose` reads it, including environment-variable expansion and `-` for stdin (FR4). Relative `schema.file` paths resolve against the config file's directory, or the working directory when the config is read from stdin, as they do for `supergraph compose`. `--subgraph <NAME>`, repeatable, limits the save to those subgraphs; without it, every eligible subgraph in the file is saved (FR39).

  A subgraph the save doesn't include keeps its schema from the base revision.
- **FR39**: With `--config`, a subgraph is eligible when its schema comes from a local file (`schema.file`) or inline SDL (`schema.sdl`). Each eligible subgraph's `routing_url` is saved with it. Without a `routing_url`, the subgraph keeps the routing URL it has in the proposal. A subgraph whose schema comes from a graph ref or from introspecting a running subgraph isn't eligible and is skipped. Rover reports each skipped subgraph on stderr and in `data.skipped_subgraphs`:

  > Skipped `reviews`: its schema comes from `inventory@current`, not a local file. Only local schemas are saved to a proposal.

  The config's `federation_version` is ignored. The proposal's federation version is GraphOS's.
- **FR40**: These are usage errors, reported before any request:
  - a missing required option;
  - `--config` given together with `--name`, `--schema`, or `--routing-url`;
  - `--name` without `--schema`, or the other way round;
  - `--subgraph` without `--config`;
  - a `--subgraph` name that isn't in the config, or that isn't eligible;
  - a config with no eligible subgraph left to save;
  - an unreadable schema or config file, or `-` passed to more than one option (FR4).
- **FR41**: **No-op.** If every subgraph being saved already matches the latest revision in schema and routing URL, Rover must save nothing and report `saved: false` with the latest revision's ID and check state, whether or not the latest revision is the base revision. Only the subgraphs being saved are compared. Text output:

  > No changes to save: `products` already matches the latest revision (`rev-9f…`) of `inventory@p-101`.

- **FR42**: **Concurrent revision.** If the base revision isn't the latest and FR41 didn't apply, Rover must fail with the revision-out-of-date error, reason `concurrent_revision` (§3.14), save nothing, and never retry on its own. The error names both revisions and who saved the newer one:

  > `inventory@p-101` has a newer revision (`rev-b2…`, saved by Ada Lovelace at 2026-12-01T11:02:00Z) than `rev-9f…`. Nothing was saved. Run `rover proposal describe inventory@p-101` to see it, then retry with `--base-revision rev-b2…` if you still want to save.

  The JSON error carries `base_revision_id`, `latest_revision_id`, and the newer revision's author as fields.
- **FR43**: A base revision that GraphOS reports with no launch is accepted only if it's the latest revision. Detecting a concurrent revision then rests on Rover's own check of the latest revision just before saving, the same narrowed window as FR71.
- **FR44**: A proposal in `closed` or `implemented` can't take a revision. Rover reports GraphOS's refusal with the status error of §3.14.
- **FR45**: Rover must attach the same git context to the revision that `rover subgraph publish` attaches to a publish, detected the same way, so a reviewer can trace a revision to its commit.
- **FR46**: **Waiting.** By default, after saving, Rover waits for the revision's composition and checks to finish, up to the checks timeout Rover already applies to `rover subgraph check`, and reports the final result. `--wait-timeout-seconds <N>` overrides the limit for this call, and `--no-wait` returns as soon as the revision is saved. Rover never waits for a review.
- **FR47**: **Exit codes.**

  | Outcome | Exit |
  |---|---|
  | Revision saved, or nothing to save (FR41), and checks passed | 0 |
  | Any error; nothing saved | 1 |
  | Revision saved and composed; checks failed | 2 |
  | Revision saved; checks still pending when Rover returned (`--no-wait`, or the limit passed) | 3 |
  | Revision saved; it didn't compose | 4 |

  For FR41's no-op, the exit code follows the latest revision's check state by the same table. In each saved case `data.success` is `true` and `data.saved` tells a caller a revision exists; `check_state` tells them its outcome. A no-op on a revision with no checks reports `not_run` and exits 0.
- **FR48**: **Side effects.** On a saved revision, text output must state:

  > Saved revision `rev-c3…` to `inventory@p-101`. Routers running against the proposal's variant now serve it.

  The help text for `revise` must say the same.
- **FR49**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "graph_id": "inventory",
      "saved": true,
      "revision_id": "rev-c3…",
      "base_revision_id": "rev-9f…",
      "subgraphs": ["products"],
      "skipped_subgraphs": [{ "name": "reviews", "source": "graph_ref" }],
      "composition": { "succeeded": true, "errors": [] },
      "launch": { "launch_id": "l-78…", "state": "completed" },
      "check_state": "pending",
      "checks": [],
      "waited_seconds": 300,
      "side_effects": ["proposal_variant_updated"],
      "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home",
      "success": true
    },
    "error": null
  }
  ```

  `checks` and `launch` have FR19's shape. `waited_seconds` is `0` with `--no-wait`. `skipped_subgraphs[].source` is `graph_ref` or `introspection`, and the field is `[]` when nothing was skipped (FR39). `side_effects` is `[]` when nothing was saved. Every `side_effects` value is documented with the command.

### 3.7 Syncing with the source variant (goal 10)

- **FR50**: `rover proposal sync <PROPOSAL_REF> --base-revision <REVISION_ID>` must bring the source variant's changes since the proposal's merge base into the proposal. GraphOS performs the merge and saves it as a merge revision, as Studio's Pull changes does. Rover never merges schemas itself. `--summary <TEXT>` is optional and defaults to `Sync with <GRAPH_ID>@<SOURCE_VARIANT>`.
- **FR51**: **Already up to date.** If GraphOS reports nothing to bring in, Rover saves nothing, reports `synced: false`, and exits 0:

  > `inventory@p-101` is already up to date with `inventory@current`.

  Rover asks GraphOS even when `source_variant_changed` (FR15) is `false` or `null`; GraphOS decides, not the flag.
- **FR52**: The base revision and status rules of `revise` apply: FR42's concurrent-revision error, with the same no-retry rule, and FR44's refusal of a `closed` or `implemented` proposal.
- **FR53**: **Conflicts.** If a subgraph changed both in the proposal and on the source variant and GraphOS can't merge it, Rover saves nothing and fails with the sync-conflict error (§3.14), naming each conflicting subgraph and how to resolve it:

  > `products` changed both in `inventory@p-101` and on `inventory@current`, and GraphOS can't merge it. Nothing was saved. Compare `rover subgraph fetch inventory@p-101 --name products` with `rover subgraph fetch inventory@current --name products`, then pass the resolved schema: `rover proposal sync inventory@p-101 --base-revision rev-9f… --name products --schema <PATH>`.

  `data.conflicts` lists the conflicting subgraphs.
- **FR54**: **Resolutions.** A caller resolves conflicts by passing schemas in `revise`'s two forms (FR38): `--name`/`--schema`/`--routing-url` for one subgraph, or `--config` with `--subgraph` for several. FR39's eligibility rules and FR40's usage errors apply. A schema is accepted only for a subgraph GraphOS reports in conflict. A schema for any other subgraph is refused with the subgraph-input-doesn't-apply error, reason `not_in_conflict` (§3.14), and nothing is saved, so `sync` can't be used to make proposal changes that skip `revise`. If some conflicts are left unresolved, FR53's error is reported again for just those, and nothing is saved.
- **FR55**: Waiting, exit codes, side effects, and git context work as for `revise` (FR45–FR48), applied to the merge revision. The side-effect text is:

  > Saved merge revision `rev-d4…` to `inventory@p-101`, bringing in changes from `inventory@current`. Routers running against the proposal's variant now serve it.

- **FR56**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "graph_id": "inventory",
      "source_variant": "current",
      "synced": true,
      "revision_id": "rev-d4…",
      "base_revision_id": "rev-9f…",
      "is_merge": true,
      "resolved_subgraphs": ["products"],
      "conflicts": [],
      "composition": { "succeeded": true, "errors": [] },
      "launch": { "launch_id": "l-81…", "state": "completed" },
      "check_state": "passed",
      "checks": [],
      "waited_seconds": 180,
      "side_effects": ["proposal_variant_updated"],
      "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home",
      "success": true
    },
    "error": null
  }
  ```

  `resolved_subgraphs` lists the subgraphs whose schemas the caller supplied. It doesn't list everything the merge brought in: that needs a field the Platform API doesn't have yet (§7), so the field is left out rather than guessed. `checks` and `launch` have FR19's shape, and `side_effects` follows FR49.

### 3.8 Editing the title and description (G4)

- **FR57**: `rover proposal edit <PROPOSAL_REF>` accepts `--title <TITLE>` and `--description <TEXT>`. At least one is required. `--description` replaces the whole description with the given text, as FR29 describes it: plain text for reviewers, not parsed by Rover, not a patch, and never a schema change. Schema changes are saved with `revise`.
- **FR58**: When the current description ends in a creation key line (FR32), a new description keeps that line as its last line unless `--drop-key` is given. If the new description already ends in a creation key line, Rover uses it as given and doesn't append another. Rover never adds a key on `edit`.
- **FR59**: Title and description are separate changes in GraphOS. If one succeeds and the other fails, Rover reports which applied: `data.title_updated` and `data.description_updated` are booleans, `data.success` is `false`, the exit is non-zero, and `error` describes the failed change. Re-running the command is safe: setting a field to its current value changes nothing.

### 3.9 Changing status (G4, §5.6)

- **FR60**: `rover proposal set-status <PROPOSAL_REF> <STATUS>` accepts `draft`, `open`, or `closed`. `approved` or `implemented` is a usage error, with this text:

  > Rover can't set a proposal to `approved`. GraphOS sets it when the proposal has the approvals the graph requires. To record your approval, run `rover proposal review inventory@p-101 --revision <REVISION_ID> --approve`, using the latest revision ID from `rover proposal describe inventory@p-101`.

  > Rover can't set a proposal to `implemented`. GraphOS sets it when the proposal's changes are published to its source variant. To publish them, run `rover subgraph publish <GRAPH_ID>@<SOURCE_VARIANT> --name <SUBGRAPH> --schema <PATH>`.

  Both messages use the proposal reference as given. Rover makes no request, so it doesn't fill in the revision ID or the source variant.
- **FR61**: Rover follows GraphOS's transition rules and adds none. A transition GraphOS refuses fails with the status error of §3.14, naming the current status and the requested one.
- **FR62**: Setting the status the proposal already has changes nothing, exits 0, and reports `changed: false`.
- **FR63**: Moving to `open` must state its side effect in text output and help text:

  > `inventory@p-101` is open for feedback. GraphOS assigns the graph's default reviewers.

  JSON: `side_effects` contains `default_reviewers_assigned`.
- **FR64**: The JSON payload carries `proposal_id`, `previous_status`, `status`, `changed`, `side_effects`, and `url`.

### 3.10 Managing reviewers (G5, G8, §5.6)

- **FR65**: `rover proposal update-reviewers <PROPOSAL_REF>` accepts `--add <USER_ID>` and `--remove <USER_ID>`, each repeatable. At least one is required. A user ID in both is a usage error.
- **FR66**: Adding a user already requested, or removing one not requested, is not an error and changes nothing for that user. Rover doesn't report whether a given ID actually changed anything, because it can't read requested reviewers before FR101's dependency lands.
- **FR67**: Adding reviewers to an `open` proposal must say so in text output and help text:

  > Requested review from 2 people on `inventory@p-101`.

- **FR68**: The help text must say that GraphOS requires a user credential to request reviewers, and that a reviewer must be a member of the organization.
- **FR69**: The JSON payload carries `proposal_id`, `add` and `remove` (the user IDs Rover asked GraphOS to add and remove, exactly as given) and `url`. Once FR17 ships, a caller confirms the result with `describe`.

### 3.11 Reviewing (G5, §5.1, §5.3)

- **FR70**: `rover proposal review <PROPOSAL_REF> --revision <REVISION_ID>` requires exactly one of `--approve` or `--reject`, and accepts `--comment <TEXT>`. `--revision` is required.
- **FR71**: **Stale revision.** Immediately before submitting, Rover must read the proposal's latest revision. If it isn't `--revision`, Rover fails with the revision-out-of-date error, reason `stale_review` (§3.14), and records nothing:

  > `rev-9f…` is no longer the latest revision of `inventory@p-101`; `rev-b2…` is. Nothing was recorded. Review `rev-b2…` with `rover proposal describe inventory@p-101`, then pass `--revision rev-b2…`.

  The help text must say the check narrows but doesn't close the window in which a new revision can be saved (§6).
- **FR72**: **Failed checks.** When approving a revision whose check state is `failed`, Rover must name the failed check tasks and require confirmation:
  - In an interactive terminal, with text output and without `--confirm-failed-checks`, Rover prompts:

    > Checks failed on `rev-9f…`: operations, lint. Approving counts toward the approvals this proposal needs, and can make it approved. Approve anyway? [y/N]

    Anything but `y` or `yes` cancels: nothing is recorded and the command exits 1 with the confirmation error.
  - Otherwise — not a terminal, or `--format json` — without `--confirm-failed-checks`, Rover fails with the confirmation-required error, reason `failed_checks` (§3.14), before any write, listing the failed tasks as a field and naming the option:

    > Checks failed on `rev-9f…`: operations, lint. Nothing was recorded. To approve anyway, pass `--confirm-failed-checks`.

  - `--confirm-failed-checks` approves without prompting.
- **FR73**: **Checks not passed yet.** When approving a revision whose check state is `pending` or `not_run`, Rover must fail with the confirmation-required error, reason `checks_not_passed` (§3.14), unless `--ignore-pending-checks` is given — in a terminal too, with no prompt:

  > Checks are still running on `rev-9f…`. Nothing was recorded. Wait for them with `rover proposal describe inventory@p-101`, then try again. To approve now, pass `--ignore-pending-checks`: the approval counts toward the approvals this proposal needs immediately, whatever the checks later find.

  For `not_run` the first sentence is "Checks didn't run on `rev-9f…`." and the suggestion is to re-run them in Studio. The JSON error carries `check_state`.
- **FR74**: An approval made with `--ignore-pending-checks` must repeat the warning in its output, in text and as `data.warnings`, so the risk is on record wherever the output ends up. If checks turn out to have failed, `--ignore-pending-checks` alone doesn't also confirm them: a revision whose check state is `failed` at submit time needs `--confirm-failed-checks`.
- **FR75**: `--reject` requires no confirmation and is subject to FR71 only.
- **FR76**: Reviewing requires a user credential. With a credential that isn't one, Rover fails before any request with the credential error of §3.14:

  > Reviewing a proposal records a person's decision, which requires a user credential. The current credential (`$APOLLO_KEY`) is a graph API key. Use a personal API key or run `rover auth login`.

  The parenthetical names the credential's origin as `rover auth whoami` reports it.
- **FR77**: GraphOS's reviewer rules apply unchanged. A caller who isn't a requested reviewer, or who is the proposal's author, gets the reviewer error of §3.14.
- **FR78**: Submitting a review again replaces the caller's earlier review, as GraphOS does. Running the same command twice leaves one review.
- **FR79**: An approval must state its effect, and whether it made the proposal approved:

  > Approved `rev-9f…` of `inventory@p-101` as Grace Hopper. The proposal is now approved.

  or "The proposal needs more approvals before it's approved." The help text must say an approval is recorded as the credential owner's and counts toward the graph's required approvals.
- **FR80**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "revision_id": "rev-9f…",
      "decision": "approved",
      "reviewer": { "id": "user-123", "name": "Grace Hopper" },
      "check_state": "passed",
      "proposal_status": "approved",
      "became_approved": true,
      "warnings": [],
      "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home",
      "success": true
    },
    "error": null
  }
  ```

### 3.12 Reporting implementation after a publish (G6)

- **FR81**: After `rover subgraph publish` (and `rover graph publish` where it publishes subgraphs) finishes its launch to a variant, Rover must report each proposal created from that variant, touching a published subgraph, that the publish fully or partially implemented. That includes a `draft` proposal whose changes are now all published, reported as becoming implemented when it's opened.
- **FR82**: Each reported proposal carries its proposal ID, title, `implementation.state` (`partial` or `full`), status after the publish, and Studio link. Text output adds one line per proposal after the publish's existing output:

  > Implemented proposal `p-101` (Add Product.weight). Status: implemented.

- **FR83**: The publish's JSON payload gains `implemented_proposals`, an array of those entries. It's `[]` when no proposal was affected, and `null` when Rover couldn't determine the answer, because the launch didn't finish within the checks timeout or the lookup failed. Text output then says:

  > Couldn't confirm which proposals this publish implemented. Run `rover proposal list inventory --source-variant current --subgraph products` and describe them to check.

- **FR84**: A failure to determine implementation never changes the publish's own exit code or `success`. The publish happened.
- **FR85**: Nothing else about `subgraph publish` or `graph publish` changes, and no other command creates, revises, or changes a proposal as a side effect.

### 3.13 Help text and discoverability (G9, §5.9)

- **FR86**: Every command's help text must describe what it does, every option, whether it reads or writes, its side effects (FR48, FR63, FR79), and which credential type it needs where one is required (FR68, FR76).
- **FR87**: The help text for `proposal` must describe the editing workflow end to end: `list` or `create`, `describe` for the latest revision, `diff` to see its changes as a patch, `rover subgraph fetch <GRAPH_ID>@<PROPOSAL_ID>` to get the schemas, local editing with `rover supergraph compose` and `rover subgraph lint`, and `revise` to save.
- **FR88**: The documentation for `rover subgraph fetch` and `rover subgraph publish` must stop saying that proposals can only be edited in Studio, and point to `rover proposal revise`.

### 3.14 Errors (§5.3, G8)

- **FR89**: Rover must not evaluate roles, authorship, reviewer requests, or plan entitlement itself, except where FR76 checks the credential type and FR71–FR73 refuse a review GraphOS would accept.
- **FR90**: Every failure has a stable error code, surfaced as `error.code` in JSON output and in the printed error, and documented in the generated error reference. Failures of the same kind share a code, reusing one Rover already has where it fits, and a stable `error.details.reason` tells them apart. The message differs per failure. GraphOS reports only not-found, permission, and validation errors, so the codes and reasons marked † are inferred from what Rover read just before the write (FR91).

  | Error | Code | `details.reason` |
  |---|---|---|
  | Permission | existing E033 | `permission_denied` (GraphOS refused, including a credential of the wrong type, FR92); `user_credential_required` (FR76); `not_requested_reviewer` †, `author_cannot_review` † (FR77) |
  | Confirmation required | existing E062 | `failed_checks` (FR72); `checks_not_passed` (FR73) |
  | Subgraph not found | existing E009 | none (FR25) |
  | Composition failed | existing E027 | none. A revision saved but didn't compose: FR47's exit 4, with `data.saved: true` |
  | Proposal lookup | new | `not_found`; `ambiguous_key` (FR31) |
  | Revision out of date | new | `concurrent_revision` † (FR42); `stale_review` (FR71) |
  | Status can't take this action | new | none † (FR44, FR61) |
  | Sync conflict | new | none (FR53) |
  | Subgraph input doesn't apply | new | `no_changes` (FR30); `not_in_conflict` (FR54) |
  | Proposals unavailable | new | none † (FR93) |

  A GraphOS refusal Rover can't classify is reported as Rover reports any other GraphOS error, with GraphOS's message unchanged and no proposal-specific code. E062's documentation is generalized to cover any action that needs an explicit confirmation, not only `auth grants revoke`.
- **FR91**: Rover infers anything marked † only from state it has read, never from GraphOS's message text:
  - **Concurrent revision**: the latest revision Rover read just before saving isn't the base revision. A validation refusal of the save itself is reported unclassified.
  - **Status can't take the action**: GraphOS refused, and the status Rover read before the write is `closed` or `implemented` for `revise`, or the requested transition for `set-status`.
  - **Reviewer rules**: GraphOS refused a review and the caller is the proposal's author. "Not a requested reviewer" is inferred only once requested reviewers can be read (FR17); until then that refusal is E033 with `permission_denied`, or unclassified, with GraphOS's message.
  - **Proposals unavailable**: only once GraphOS's signal for it is confirmed (§7). Until then, it's reported unclassified.
- **FR92**: A permission refusal must name the action and the graph, and, when the credential isn't a user credential, say that the action may require one:

  > You don't have permission to create proposals on graph `inventory`. The current credential (`$APOLLO_KEY`) is a graph API key; this action may require a personal API key or `rover auth login`.

- **FR93**: When GraphOS reports that proposals aren't available — a graph whose plan doesn't include them, a monograph, or a contract variant — Rover must say so without implying the caller did something wrong:

  > Schema proposals aren't available for graph `inventory`. They require a federated graph on a plan that includes proposals, and can't be created from contract variants.

- **FR94**: Usage errors are reported the same way Rover reports any invalid argument and are always detected before any request.
- **FR95**: Every command supports `--format json` through the standard `{"json_version", "data", "error"}` envelope. Every timestamp is an RFC 3339 string in UTC. Statuses, decisions, and check states are the lowercase values in §2. Outcomes are fields, never only text in a message.

### 3.15 Non-interactive behavior (§5.1)

- **FR96**: No proposal command opens a browser.
- **FR97**: FR72's prompt is the only prompt any proposal command shows, and only in an interactive terminal with text output. No command waits for keyboard input otherwise.
- **FR98**: Every input can be given by option or file. A missing required input is an immediate usage error naming it.

### 3.16 Availability while a PRD question is open

- **FR99**: §3.12 ships only once it's confirmed whether GraphOS has finished matching a launch to proposals when the launch completes (§7). Until then, publish output carries no `implemented_proposals` field, and its absence isn't `null`. If the answer is that matching lags, §3.12 ships with a bounded wait after the launch, within the checks timeout, before falling back to FR83's `null`.
- **FR100**: A release must not advertise in `--help` or documentation any command, option, or field from this spec that it doesn't implement. PRD §7's sequencing applies: the first release ships §3.1–§3.6, FR18, §3.13–§3.15 for those commands; the second ships §3.8–§3.11.
- **FR101**: FR17 depends on the public Platform API reporting a proposal's requested reviewers (§7). Until it does, `describe`'s output has no `requested_reviewers` field and no requested-reviewers section in text output. The field is left out, not set to `null`, and Rover doesn't advertise it. This doesn't hold back any other part of `describe`.
- **FR102**: §3.7 depends on the public Platform API exposing GraphOS's proposal merge (§7). Until it does, Rover doesn't ship `sync`, FR15 keeps the Studio wording, and FR22 drops its last sentence. `sync` ships on its own once the dependency lands, per PRD §7.

## 4. Acceptance criteria

**An agent creates a proposal and saves a revision from files**
Given a graph `inventory` with a `products` subgraph on `current`, when `rover proposal create inventory@current --title "Add Product.weight" --name products --schema ./products.graphql --key https://github.com/acme/inventory/pull/42 --format json` runs with a `products.graphql` that adds `Product.weight`, then it waits for checks, `data.created` is `true`, `data.status` is `draft`, `data.saved` is `true`, `data.revision_id` is set, `data.check_state` is `passed`, and the exit code is 0. When `rover proposal revise inventory@p-101 --base-revision <that id> --summary "Add weight docs" --name products --schema ./products.graphql --format json` later runs with a changed file, then `data.saved` is `true`.

**Create is safe to retry with a key**
Given the proposal above, when the same `create` command runs again, then `data.created` is `false`, `data.saved` is `false`, `data.proposal_id` is `p-101`, and the graph has one proposal carrying that key. Given a first run that created `p-101` but failed to save its revision, when the same command runs again, then `data.created` is `false`, `data.saved` is `true`, and the graph still has one proposal carrying that key. When it runs without `--key`, then a second proposal is created.

**Creating with no changes creates nothing**
Given `products.graphql` matches `products` on `inventory@current`, when `rover proposal create inventory@current --title "…" --name products --schema ./products.graphql` runs, then it exits 1 with the subgraph-input-doesn't-apply code and `details.reason` `no_changes` and no proposal is created.

**A retried revise after a timeout is a no-op**
Given a `revise` that saved `rev-c3…` on the server but whose caller timed out, when the same command runs again with the same `--base-revision rev-9f…`, then nothing is saved, `data.saved` is `false`, `data.revision_id` is `rev-c3…`, and no concurrent-revision error is reported.

**A genuine concurrent revision fails**
Given someone saved `rev-b2…` in Studio with a different `products` schema after the caller read `rev-9f…`, when `revise` runs with `--base-revision rev-9f…`, then it exits 1 with the revision-out-of-date code and `details.reason` `concurrent_revision`, `error` names `rev-b2…` and its author, and the proposal's latest revision is still `rev-b2…`.

**Saving only some subgraphs compares only those**
Given a proposal changing `products` and `reviews`, when `revise` saves only `products` with a schema matching the latest revision's `products`, then nothing is saved, even if the caller's local `reviews` differs.

**Saving several subgraphs from the config you composed with**
Given a `supergraph.yaml` whose `products` and `reviews` come from local files and whose `accounts` comes from `inventory@current`, when `rover proposal revise inventory@p-101 --base-revision rev-9f… --summary "…" --config supergraph.yaml --format json` runs, then one revision saves `products` and `reviews`, and `data.skipped_subgraphs` names `accounts` with source `graph_ref`. When it runs with `--subgraph accounts`, then it's a usage error and no request is made.

**Pending checks are their own outcome**
When `revise ... --no-wait --format json` saves a revision, then `data.check_state` is `pending` and the exit code is 3. When checks later fail and `revise` runs with `--wait-timeout-seconds 600`, then the exit code is 2.

**Describe reports upstream-change tracking honestly**
Given a proposal created 2024-06-01, when `describe --format json` runs, then `data.source_variant_changed` is `null` and text output shows `Unknown (proposal predates upstream-change tracking)`.

**Describe shows implementation**
Given a proposal one of whose two changes was published to `current` in launch `l-80…`, when `describe --format json` runs, then `data.implementation.state` is `partial` and `data.implementation.changes` names that change and `l-80…`.

**The diff is a patch an editor can open**
Given `inventory@p-101` adds `Product.weight` to `products`, when `rover proposal diff inventory@p-101 --output p-101.patch` runs in a directory where `rover subgraph fetch inventory@current --name products --output products.graphql` already ran, then `p-101.patch` applies cleanly with standard patch tooling and adds the `weight` field. When the source variant has changed since the proposal was created, the stderr warning is printed and the patch file is still valid.

**Review lands only on the revision read**
Given a reviewer's agent described `rev-9f…` and a new revision `rev-b2…` was saved before the person confirmed, when `review inventory@p-101 --revision rev-9f… --approve` runs, then it exits 1 with the revision-out-of-date code and `details.reason` `stale_review` and no review is recorded.

**Failed checks need confirmation, never silently**
Given `rev-9f…`'s operations check failed, when `review ... --approve --format json` runs, then it exits 1 with the confirmation-required code and `details.reason` `failed_checks`, `error` lists `operations`, and no review is recorded. When it runs again with `--confirm-failed-checks`, then the approval is recorded.

**Pending checks block approval even in a terminal**
Given checks on `rev-9f…` are still running, when `review ... --approve` runs in an interactive terminal, then there's no prompt, it exits 1 with the confirmation-required code and `details.reason` `checks_not_passed`, and nothing is recorded. With `--ignore-pending-checks`, the approval is recorded and the output repeats the warning in `data.warnings`.

**Rejecting needs no confirmation**
Given `rev-9f…`'s checks failed, when `review ... --reject --comment "Needs a default"` runs outside a terminal, then the rejection is recorded and the exit code is 0.

**Reviewing with a graph key fails before any request**
Given `APOLLO_KEY` holds a graph API key, when `review ... --approve` runs, then it exits 1 with the permission code and `details.reason` `user_credential_required` and no request is made.

**Reaching approved and implemented from Rover**
Given a proposal opened with `set-status ... open`, when the last required reviewer runs `review ... --approve`, then `data.became_approved` is `true`. When its change is then published with `rover subgraph publish inventory@current --name products --schema ./products.graphql --format json`, then `data.implemented_proposals` contains `p-101` with `implementation.state` `full`.

**Approved and implemented can't be set directly**
When `set-status inventory@p-101 approved` runs, then it's a usage error and no request is made.

**Syncing brings upstream changes in**
Given `inventory@current` added `Review.rating` after `p-101` branched, and `p-101` doesn't touch `reviews`, when `rover proposal sync inventory@p-101 --base-revision rev-9f… --format json` runs, then `data.synced` and `data.is_merge` are `true`. `describe` then reports `source_variant_changed: false`, and `diff` shows only `Product.weight`, with no warning.

**A sync conflict needs a resolution**
Given both `p-101` and `inventory@current` changed `products` in ways GraphOS can't merge, when `sync` runs with no schemas, then it exits 1 with the sync-conflict code, `data.conflicts` names `products`, and nothing is saved. When it runs again with `--name products --schema ./products.resolved.graphql`, then the merge revision is saved. When it runs with `--name reviews --schema ./reviews.graphql` instead, then it exits 1 with the subgraph-input-doesn't-apply code and `details.reason` `not_in_conflict` and nothing is saved.

**Reads never write**
For every `list`, `describe`, and `diff` invocation in this section, the proposal's `updated_at`, reviews, reviewers, and status are unchanged afterward.

## 5. Non-goals

Everything in PRD §6 applies. In addition:

- **No automatic retry of a concurrent revision.** Rover never rereads and resaves on the caller's behalf (§6).
- **No reviewer lookup by name or email.** `update-reviewers` takes user IDs (§7).
- **No agent marker.** Rover doesn't tag proposals, revisions, or reviews as agent-made (§6).
- **No new telemetry signal for agents.** Proposal commands are counted like any other command (§6).

## 6. Decisions

Decisions taken while drafting, resolving the PRD's "resolve in the spec" questions and its two pre-scoping questions as far as the spec can.

- **The noun is `proposal`** (FR1), matching `subgraph` and `graph`: every command but `list` acts on one proposal. `persisted-queries` is plural because it names a collection a command acts on as a whole, which proposals aren't.
- **A proposal is addressed as `<GRAPH_ID>@<PROPOSAL_ID>`** (FR1, FR6), the form `rover subgraph fetch` already accepts and the public docs already show. Reusing it means the editing workflow (FR87) uses one reference throughout.
- **Status and reviewers get their own verbs rather than options on `edit`** (FR1, FR3). Opening a proposal and requesting reviewers involve other people; title and description edits don't. Separate commands let a harness allow `edit` while asking before `set-status` or `update-reviewers`, and avoid a partial failure where a title changed but the status didn't.
- **Duplicate proposals are avoided with a caller-supplied key stored in the description** (FR31–FR33), resolving the PRD's pre-scoping question. The Platform API has no field for an external key and no create-if-absent. A native key would need GraphOS to store and match something new, which is new behavior rather than the small addition PRD §6 allows. Of its three options, title matching is fragile and caller-stored IDs push state onto every pipeline. A key line in the description works on today's API, is visible to reviewers rather than hidden, survives `edit` (FR58), and fails safe: if someone deletes the line, a retry creates a new proposal instead of acting on the wrong one. It's a stopgap; if the Platform API gains a native key, Rover should move to it, keeping `--key` (§7).
- **A concurrent revision fails; Rover never retries it** (FR42). The friendlier option, rereading and resaving when the newer revision didn't touch the subgraphs being saved, still produces a revision built on a base the caller never read, which is the merge-the-caller-didn't-intend risk the PRD names. Failing never loses work, and the error carries everything needed to retry deliberately.
- **`revise` waits for checks by default** (FR46), with `--no-wait`. One-call results are what agents need (PRD §5.8) and match how `subgraph publish` already waits for its launch. CI that wants speed opts out and gets a distinct exit code (FR47) rather than a false success.
- **Distinct exit codes for each saved outcome** (FR47). PRD §5.3 requires separating success, failure, saved-but-failed, and saved-but-pending. A saved revision that didn't compose gets its own code too, because "saved but didn't compose" is the case an agent most needs to tell apart from "nothing happened."
- **Composition side effects are stated on every save** (FR48). Whether teams run routers against proposal variants is unknown; stating it costs one clause and is never wrong, while omitting it surprises exactly the teams it matters to.
- **`revise` takes one subgraph the way `subgraph publish` does, and several through the supergraph config** (FR38, FR39). Splitting a name/path pair into repeatable options would mean pairing them by order, which an optional routing URL breaks. The editing workflow already composes locally with a supergraph config, so saving from the same file avoids a second way of listing subgraphs. Only local sources are saved. A graph-ref entry is usually the source variant or the proposal itself, and saving an introspected schema would make the revision depend on whatever happened to be running. Both are skipped visibly rather than silently.
- **A proposal is created with its first revision** (FR28, FR30). An empty proposal confuses reviewers, and GraphOS's proposals check has nothing to match against it. Taking schemas at creation also makes one command enough for CI and agents. The cost is two changes in GraphOS from one command; FR35 reports a partial failure explicitly, and `--key` makes a retry finish the job. With the schema as `create`'s input, the description is plain text given by option, so stdin is only ever a schema or config.
- **`sync` asks GraphOS to merge; Rover doesn't merge** (FR50, FR53). The merge base is available only as a supergraph, not per subgraph, so Rover can't do a three-way merge. A revision Rover saved itself wouldn't count as a merge, and GraphOS would keep comparing against the old base. The caller resolves conflicts, as in Studio's merge editor. The verb is `sync` rather than `pull`, which suggests fetching to local disk.
- **The base revision is required on `revise` and `review`** (FR38, FR70). Making it optional would make the unsafe form the easy one. A caller always has it: `create` returns it and `describe` reports it.
- **Revisions carry git context like publishes** (FR45). Reviewers can trace a revision to a commit, and Rover already detects it for checks and publishes. The revision identifier GraphOS requires is not exposed as an option; its meaning is undocumented (§7), so Rover shouldn't invite callers to depend on it.
- **Agent attribution is the caller's** (§5). Rover can't tell an agent from a script and the PRD rules out detecting one. The summary, description, and review comment are already free text; Apollo's Rover agent skill should tell agents to say they made the change there.
- **Agent adoption is measured by the PRD's agent evaluations and the agent skill's own usage**, not by a new telemetry signal. Adding one would need its own review under the telemetry PRD's privacy rules and isn't needed to ship.
- **Rover uses the Platform API's terms for statuses, decisions, and check states**, lowercased (FR95), the same values the GraphOS MCP server's proposal tools are built on. The Rover team checks consistency with those tools by review when either changes; a shared test is out of proportion to the surface.
- **The stale-revision check is Rover's and is best-effort** (FR71). GraphOS accepts a review of an older revision. Rover narrows the window to the time between its read and its write, and the help text says so rather than promising more.
- **`--ignore-pending-checks` doesn't imply `--confirm-failed-checks`** (FR74). They acknowledge different risks, and a caller who overrode "not finished yet" hasn't seen which checks failed.
- **Requested reviewers are reported once the Platform API exposes them** (FR17, FR101). The public proposal type can update requested reviewers but doesn't report them. GraphOS already tracks them and Studio shows them, so exposing them is the kind of small addition PRD §6 allows, and it's tracked as a dependency rather than deferring that part of goal 1. Until it lands, `describe` ships without the field instead of waiting for it.
- **`diff` diffs against the source variant now, and says so** (FR20–FR22). The public Platform API returns a subgraph's schema only for a variant's current state. Launches record each subgraph's hash, not its schema. A revision does record its merge base (`mergeBaseSchemaPublish`), but only as a whole supergraph, so subgraph schemas at the branch point or at an earlier revision still can't be recovered. A diff against the current source variant is exact for proposals with no upstream changes, including any just brought up to date with `sync`, and is clearly flagged otherwise. The output carries only the patch so it can go straight into standard patch tooling.

## 7. Open questions

- **Which credential types can create proposals and save revisions** (PRD §9, pre-scoping). This spec is written to be correct either way — Rover reports GraphOS's refusal with a hint (FR92) and pre-checks only for reviewing (FR76) — but the first release's CI story depends on the answer and it must be confirmed against the Platform API before that release is scoped.
- **Whether a native creation key can be added to the Platform API.** FR32's description line is a stopgap. Confirm with the proposals team that a trailing `Rover-Key:` line in a description is acceptable in Studio, and whether a native key is planned.
- **Whether matching a launch to proposals finishes with the launch** (PRD §9). Gates §3.12 per FR99.
- **What the revision identifier means** to GraphOS, and whether it should be the commit SHA.
- **Dependency: exposing requested reviewers in the public Platform API.** Needed for FR17, so an agent can see who still needs to review. To be agreed with the team that owns the API and tracked as a dependency (PRD §6).
- **How a caller finds a reviewer's user ID.** Rover has no command to look up organization members; until one exists, `update-reviewers` users need the ID from Studio or the Platform API. Raise it with the team that owns the API alongside the requested-reviewers dependency.
- **Dependency: exposing GraphOS's proposal merge in the public Platform API.** Needed for §3.7 (FR102). The operation must report conflicting subgraphs without saving, accept resolved schemas for them, and save the result as a merge revision. Raise it with the team that owns the API alongside the requested-reviewers dependency.
- **Whether the API can return each subgraph's schema at the merge base, or as of any revision.** With it, `sync` could write conflict-marked files for an editor, and `diff` could diff against the branch point or between two revisions.
- **Whether a merge can report which subgraphs it brought in,** so `sync` can add a `merged_subgraphs` field.
- **Which plans include proposals,** and how GraphOS signals a plan limit, so FR93's message can be exact and FR91 can infer it.
- **What the Platform API expects as the previous launch when the base revision has none** (for example, a new proposal's first revision). FR43 assumes the save is still possible.
- **Whether GraphOS's proposal lookup accepts the `p-101` form,** and if not, how Rover maps a `p-101` ID to a proposal.
- **Which direction the proposal list is sorted in.** FR8 assumes newest first.
- **Whether the list's total count respects filters.** FR9 reports `null` if it doesn't.
- **Whether a proposal created through the API starts in `draft`** (FR34).

## 8. Test obligations

- Snapshot the text and JSON output of every command in this spec, including each error code and `details.reason` in FR90 and each exit code in FR47.
- Cover FR41's no-op against a base revision that is and isn't the latest, and FR42's conflict, with the Platform API stubbed.
- Cover FR71–FR74 for every combination of check state and override option, in and out of a terminal, and assert no write is attempted when Rover refuses.
- Cover FR31's three outcomes (none, one, more than one matching key), with and without changes to save on the existing proposal, FR30's nothing-to-propose refusal, FR35's partial failure and its retry with `--key`, and FR58's key preservation on `edit`.
- Cover `sync` already up to date, merging cleanly, conflicting, resolving, a resolution for a subgraph not in conflict, and a concurrent revision, with the Platform API stubbed.
- Assert `list`, `describe`, and `diff` issue no mutating request.
- Apply `diff`'s output with standard patch tooling against fetched base files for a modified, an added, and a removed subgraph, and cover FR23's single re-read.
- Cover each inference in FR91, including a GraphOS refusal that matches none of them and is reported unclassified with GraphOS's message.
