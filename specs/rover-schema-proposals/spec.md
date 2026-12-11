# Spec: Schema proposals in Rover

- **PRD:** [prd.md](./prd.md)

## 1. Purpose and scope

This spec defines the observable contract for working with GraphOS schema proposals from Rover: listing and describing proposals, creating them, saving revisions from local schema files, changing their status, title, and description, managing reviewers, reviewing, and pulling the source variant's changes in. It covers PRD goals 1–10 and every agent requirement in PRD §5. Comments (PRD §7, "Later, if wanted") are out of scope.

It describes what Rover must do under which conditions and the exact user-facing surface involved: commands, arguments, options, message text, JSON fields, exit codes, and error classes. It does not describe how any of it is built.

Two things are deliberately outside it:

- **Authorization** is the Platform API's. Rover never decides whether a caller may create, edit, review, or change the status of a proposal. It reports the server's decision consistently (§3.15). The one authorization-related exception is the guards Rover adds on top of a review (§3.12), which only ever make Rover refuse something GraphOS would have allowed, never the reverse.
- **Credential resolution** is unchanged. Proposal commands authenticate the same way every other Platform API command does.

Parts of this contract depend on additions to the public Platform API. Most expose something GraphOS already has; the creation key is a small new capability, because GraphOS would have to store a caller-chosen key and filter proposals by it. §3.17 states what a release does until each lands, and §7 lists them.

Requirements are tagged with the PRD goal or §5 requirement they realize, e.g. `(G3)` or `(§5.4)`.

## 2. Terminology

- **Proposal**: a GraphOS schema proposal. Identified by its **proposal ID**, the name GraphOS gives the proposal's own variant (`p-0`, `p-1`, … within a graph, for example `p-101`), shown in its Studio URL and already accepted by `rover subgraph fetch <GRAPH_ID>@<PROPOSAL_ID>`.
- **Proposal reference**: `<GRAPH_ID>@<PROPOSAL_ID>`, for example `inventory@p-101`. Every command that acts on one proposal takes this as its first positional argument.
- **Source variant**: the variant a proposal was created from.
- **Implementation variant**: the variant whose publishes implement a graph's proposals: the variant the graph sets for this, or, when it sets none, each proposal's source variant. GraphOS matches publishes to proposals; Rover doesn't.
- **Revision**: one saved state of a proposal's subgraph schemas. Identified by its **revision ID**. The **latest revision** is the most recent one.
- **Base revision**: the revision a caller read before acting, named explicitly on a write so Rover can detect that it's no longer the latest.
- **Checks**: the composition and schema checks GraphOS runs on a revision after it's saved. Their **check state** is exactly one of `passed`, `failed`, `pending` (still running), or `not_run` (GraphOS reports no check for the revision). Each individual **check task** also has a state, one of `passed`, `failed`, `pending`, or `blocked` (a task it depends on failed).
- **Status**: one of `draft`, `open`, `approved`, `closed`, `implemented`. A **settable status** is one a client may request: `draft`, `open`, `closed`. GraphOS alone sets `approved` and `implemented`.
- **Decision**: a review's outcome, `approved` or `not_approved`.
- **Match**: two schemas match when they define the same schema, ignoring comments, whitespace, commas, and other formatting. Descriptions and the content of every definition count. Reordering definitions counts as a change. Two routing URLs match when they are equal as written. If either schema can't be parsed, the comparison is of the text alone, with line endings and one trailing newline normalized. A comment-only or formatting-only edit is therefore a no-op, and the saved revision keeps its earlier comments.
- **Creation key**: a caller-chosen string, stored by GraphOS on the proposal, that identifies it across retries of `create` (§3.5).

---

## 3. Functional requirements

### 3.1 Command surface (G7, §5.5)

- **FR1**: The noun is `proposal`. Rover must provide these commands:

  | Command | Reads or writes | What it does |
  |---|---|---|
  | `rover proposal list <GRAPH_ID>` | reads | Lists a graph's proposals. |
  | `rover proposal describe <PROPOSAL_REF>` | reads | Reports one proposal: its status, latest revision, checks, reviews, and whether the source variant has moved. |
  | `rover proposal diff <PROPOSAL_REF>` | reads | Prints the proposal's schema changes as a patch. |
  | `rover proposal create <GRAPH_REF>` | writes | Creates a proposal from a source variant and saves your local subgraph schemas as its first revision. |
  | `rover proposal update <PROPOSAL_REF>` | writes | Saves your local subgraph schemas as a new revision of an existing proposal, then waits for checks. |
  | `rover proposal merge-source <PROPOSAL_REF>` | writes (reads only with `--dry-run`) | Brings the proposal up-to-date with any drift in the source variant in GraphOS. Changes nothing on your disk unless you pass `--write-merged`. Takes your schemas only to resolve conflicts. With `--dry-run`, previews the merge and saves nothing. |
  | `rover proposal reword <PROPOSAL_REF>` | writes | Changes the title or description. Never touches schemas, so it makes no revision and runs no checks. |
  | `rover proposal set-status <PROPOSAL_REF> <STATUS>` | writes | Moves the proposal between `draft`, `open`, and `closed`. |
  | `rover proposal reviewers list <GRAPH_ID>` | reads | Finds the reviewer IDs you can request. |
  | `rover proposal reviewers update <PROPOSAL_REF>` | writes | Changes who is asked to review. |
  | `rover proposal review <PROPOSAL_REF>` | writes | Records your approval or rejection of the latest revision. |

  Each write command answers one question: whose schemas change, and where do they come from? `create` and `update` save schemas you wrote, as a new proposal's first revision and as a new revision of an existing one. `merge-source` saves schemas GraphOS merged from the source variant, plus any conflict resolutions you supply. `reword`, `set-status`, `reviewers update`, and `review` change no schemas at all.
- **FR2**: `list`, `describe`, `diff`, `reviewers list`, and `merge-source --dry-run` (FR103) must make no change to any proposal, review, reviewer list, or status, and must have no side effect visible to anyone else.
- **FR3**: Each write command performs one kind of change. Creating a proposal includes saving its first revision, because a successful create always includes its first revision. A `merge-source` run's resolved schemas are part of the merge it saves, not a separate change. Approving and rejecting are reachable only through `review`. No other command records a review.
- **FR4**: Every command accepts the same authentication, profile, and output options as other Platform API commands, and `--format json`. Files follow Rover's existing conventions:
  - **Output:** every command writes its output, text or JSON, to stdout, or to the file named by the global `--output <PATH>` option. With `--output`, stdout stays empty and stderr gets Rover's usual confirmation line. No proposal command has its own output-file option.
  - **Input:** every option that reads a file takes a path, or `-` to read stdin, as `rover subgraph publish --schema` and `rover supergraph compose --config` do. At most one option in an invocation may read stdin; passing `-` to two is a usage error. An unreadable input file is a usage error, reported before any request.
- **FR5**: `<GRAPH_REF>` in `create` is `<GRAPH_ID>@<VARIANT>` and names the source variant. If the variant is omitted, Rover uses `current`, as it does for every other graph reference. When the variant is omitted, text output states the variant Rover used, for example `Using source variant inventory@current.`, and `data.source_variant` carries it.
- **FR6**: A `<PROPOSAL_REF>` whose part after `@` doesn't start with `p-` is a usage error, rejected before any request, with this text:

  > `inventory@current` isn't a proposal reference. Pass the proposal's ID, for example `inventory@p-101`. Run `rover proposal list inventory` to find it.

### 3.2 Listing proposals (G1, §5.7)

- **FR7**: A proposal reference names the proposal's own variant. A reference to a variant that doesn't exist, or isn't a proposal, fails with the lookup error, reason `not_found` (§3.15).
- **FR8**: `rover proposal list <GRAPH_ID>` must accept:
  - `--status <STATUS>`, repeatable, any of the five statuses;
  - `--source-variant <VARIANT>`, repeatable;
  - `--subgraph <NAME>`, repeatable, matching proposals that change that subgraph;
  - `--limit <N>`, default 25, at most 50, the Platform API's limit; a larger value is a usage error, reported before any request;
  - `--offset <N>`, default 0.

  Values within one option are combined with OR, different options with AND. With no `--status`, every status is listed.
- **FR9**: Proposals are reported most recently created first; proposals created at the same moment are ordered by ID. Each entry carries: proposal ID, title, status, source variant, author, created and updated times, latest revision ID, the latest revision's check state, and the Studio link.
- **FR10**: The list reports one page. `total_count` is the number of proposals matching the filters, and is never `null`. `next_offset` is the offset of the next page, or `null` when no proposals remain after this page. Text output ends with this line when more remain:

  > Showing 25 of 112 proposals. Pass `--offset 25` for more.

- **FR11**: With no matching proposals, text output says so and the command exits 0:

  > Graph `inventory` has no proposals matching these filters.

- **FR12**: The JSON payload is:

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

- **FR13**: `rover proposal describe <PROPOSAL_REF>` must report: proposal ID, title, description, status, source variant, implementation variant, author, created and updated times, Studio link, whether the source variant has changed since the proposal was created, the latest revision, the requested reviewers (FR18), the reviews, and implementation.
- **FR14**: The latest revision is reported with its ID, summary, author, creation time, the subgraphs it changes, its check state and, per check task, the task's name and state, its composition result, its launch's ID and state, and its schema changes.
- **FR15**: Schema changes are reported as a list of individual changes to the proposal's API schema relative to its source variant, as the revision's operations check reports them — each with a change code, a severity (`failure` or `notice`), and a one-line description — not as full schemas. Changes aren't attributed to subgraphs, because GraphOS computes them on the composed schema. `changes` is `null` until the operations check has completed, and when it didn't run. At most 100 are reported by default; `--max-changes <N>` raises or lowers that. When changes are omitted, `changes_truncated` is `true` and text output ends with:

  > Showing 100 of 342 changes. Pass `--max-changes 342` for all of them, or run `rover subgraph fetch inventory@p-101 --name <SUBGRAPH>` for a full schema.

- **FR16**: `source_variant_changed` is `true` or `false` for a proposal created on or after 2024-11-15, and `null` for one created before, because GraphOS doesn't track it for those. Text output renders `null` as `Unknown (proposal predates upstream-change tracking)`, never as `No`. When it's `true`, text output adds:

  > The source variant has changed since this proposal was created. Run `rover proposal merge-source inventory@p-101 --base-revision rev-9f…` to bring the changes in before saving another revision.

  Until `merge-source` ships (FR100), the message instead says to pull the changes in GraphOS Studio.

- **FR17**: Each review is reported with its reviewer, decision, the revision ID it was given against (`null` when GraphOS no longer reports it), whether it's for the latest revision (`false` when the revision ID is `null`), whether GraphOS has dismissed it, its comment if any, and its time.
- **FR18**: Each requested reviewer is reported with their ID, name, and whether they've reviewed the latest revision. Requested reviewers include the graph's default reviewers that GraphOS assigned when the proposal was opened. A requested reviewer who hasn't reviewed is reported with `reviewed_latest_revision: false`, so a caller can see who still needs to review.
- **FR19**: Implementation is reported as `implementation.state` — `none`, `partial`, or `full` — and a list of implemented changes, each with its subgraph, its diff type (lowercased, for example `add_field`), the schema coordinate or value it applies to, and the launch ID that implemented it, for example `{ "subgraph": "products", "type": "add_field", "coordinate": "Product.weight", "launch_id": "l-80…" }`. These use a different shape from `latest_revision.changes` because GraphOS reports them differently. This ships with `describe` in its first release (PRD §7), so implementation is never missing from `describe`'s output in any release. The only fields `describe` may gain after its first release are `requested_reviewers` (FR99) and `implementation_variant` (FR102), and only as additions.
- **FR20**: The JSON payload is:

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
      "implementation_variant": "current",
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

  `checks[].task` is one of `composition`, `operations`, `lint`, `proposals`, `filter`, `downstream`, or `custom`. A task type that Rover doesn't recognize is reported as `other` with its state rather than dropped, so `check_state` and `checks` never disagree. Examples elsewhere in this spec show `checks` as `[]` for brevity. `checks[].state` is a check-task state from §2. `launch.state` is one of `initiated`, `completed`, `failed`, or `superseded`. `launch` is `null` when the revision has no launch; `composition` is `null` while the launch is pending.

### 3.4 Diffing a proposal (G3, §5.7)

- **FR21**: `rover proposal diff <PROPOSAL_REF>` must print, for each subgraph the proposal changes, a unified diff from the source variant's current schema for that subgraph to the proposal's. `--subgraph <NAME>`, repeatable, limits the diff to those subgraphs. `--context <N>` sets the number of context lines, default 3.
- **FR22**: Text output is only the patch, written to stdout, or to the file named by Rover's global `--output <PATH>` option, as every other command's output is. It takes this form:

  ```
  --- a/products.graphql
  +++ b/products.graphql
  @@ -12,6 +12,7 @@ type Product @key(fields: "id") {
  ```

  The patch is in the standard unified diff format, with one leading path component (`a/`, `b/`) to strip. An added subgraph is diffed from `/dev/null` and a removed one to `/dev/null`. It must apply with standard patch tooling in a directory holding each subgraph's schema as `<NAME>.graphql`. Everything else goes to stderr, so the output is always a valid patch, and it never contains color codes outside an interactive terminal.
- **FR23**: The base is the source variant as it is now, not as it was when the proposal branched. When `source_variant_changed` (FR16) is `true` or `null`, Rover must warn on stderr:

  > The source variant has changed since this proposal was created, or Rover can't tell whether it has. This diff includes those changes, shown as if the proposal had reverted them. Run `rover proposal merge-source` first for a diff of only the proposal's changes.

- **FR24**: The diff reflects exactly one revision, reported as `revision_id` (in text output, on stderr, so stdout stays the patch alone). If a new revision is saved while Rover is reading, Rover reads again once. If the latest revision changes again, Rover fails with the concurrent-revision error and prints no patch. A caller who reviews a diff can then pass its `revision_id` to `review --revision`, knowing it's the revision they read.
- **FR25**: A routing-URL change isn't part of the patch. Text output reports it on stderr:

  > `products` routing URL: `https://old…` → `https://new…`

- **FR26**: When the proposal changes nothing in the subgraphs being diffed, stdout is empty, stderr says so, and the command exits 0. With `--subgraph`, stderr names every subgraph that was named, on one line:

  > `inventory@p-101` (revision `rev-9f…`) doesn't change `products`, `reviews`.

  With no `--subgraph`, it says:

  > `inventory@p-101` (revision `rev-9f…`) doesn't change any subgraph.

  When some of the subgraphs named with `--subgraph` change and others don't, stdout carries the patch for those that do, and stderr names the ones that don't on one line in the same form.

  A `--subgraph` that's in neither the proposal nor the source variant fails with the subgraph-not-found error (§3.15) and prints no patch.
- **FR27**: `diff` prints full patches with no cap. It's the explicit request for full content, the way `rover subgraph fetch` is. Its help text says so and suggests `--subgraph` to narrow the output, and `describe` stays the summary (FR15).
- **FR28**: The JSON payload is:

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

  `change` is `modified`, `added`, `removed`, or `unchanged`. `unchanged` appears for every subgraph named with `--subgraph` that the proposal doesn't change, so a caller never has to infer it from absence. `routing_url` is `{ "from": …, "to": … }` when the URL changed, otherwise `null`. `warnings` repeats every warning FR23 and FR25 print on stderr. `base` is always `source_variant_current` in this spec. The field exists so a later release can diff against the branch point without changing the shape. With `--format json --output <PATH>`, this payload is written to the file, as for any other command.

### 3.5 Creating a proposal (G2, §5.4)

- **FR29**: `rover proposal create <GRAPH_REF> --title <TITLE>` must create a draft proposal from the source variant, save the given subgraph schemas as its first revision, and report the proposal's ID, status, and Studio link along with the revision's outcome. `--title` is required. The subgraphs to save are required, in the same two forms `update` takes (FR39): `--name`/`--schema`/`--routing-url` for one subgraph, or `--config` with optional `--subgraph` for several. FR40's eligibility rules and FR41's usage errors apply. There's no base revision to name. `--summary <TEXT>` is optional and defaults to the title.
- **FR30**: `--description <TEXT>` is optional. The description is human text explaining the proposal to reviewers, shown in Studio. Rover doesn't parse it, and it doesn't change any schema. The only input `create` reads from stdin is a schema or config (`--schema -` or `--config -`, FR4).
- **FR31**: **Nothing to propose.** Before creating anything, Rover must compare the subgraphs being saved with the source variant. If every one already matches in schema and routing URL (§2), Rover creates no proposal and fails with the subgraph-input-doesn't-apply error, reason `no_changes` (§3.15):

  > Nothing to propose: `products` already matches `inventory@current`. No proposal was created.

- **FR32**: `--key <KEY>` is optional and makes `create` safe to retry. Rover passes it to GraphOS as the proposal's creation key. With it, Rover must first look up proposals on the same graph, from the same source variant, in status `draft`, `open`, or `approved`, whose creation key matches. If exactly one exists, Rover doesn't create another, reports `created: false`, and FR31 doesn't apply. It never saves over a revision someone else may have built on: if the given subgraphs already match the proposal's latest revision, nothing is saved (FR42); if the proposal still has only the revision it was created with, as after FR36's partial failure, the subgraphs are saved as its first revision; otherwise Rover saves nothing and fails with the revision-out-of-date error, reason `existing_proposal` (§3.15). `data` carries `proposal_id` and `revision_id`, and the error says how to continue:

  > `inventory@p-101` already exists for this key and has revisions. Nothing was saved. To save these schemas, run `rover proposal update inventory@p-101 --base-revision rev-b2… …`.

  If none exists, Rover creates one with the key. If more than one exists, Rover fails with the proposal-lookup error, reason `ambiguous_key` (§3.15), listing their IDs and creates nothing.
- **FR33**: A key is 1–200 characters with no line breaks; anything else is a usage error. It isn't part of the description, and `reword` never shows or changes it.
- **FR34**: Without `--key`, `create` always creates a new proposal. `--key` is required for idempotency: once the API change behind FR101 lands, a retried `create` is safe only when the same key is passed. Its help text must say so and name `--key` as the way to make retries safe, suggesting the pull request URL as a key for CI.
- **FR35**: A new proposal starts in `draft`, and `create` doesn't open it for feedback. Opening is a separate, visible step (§3.9).
- **FR36**: **Partial failure.** Creating the proposal and saving its first revision are two separate changes in GraphOS. If the proposal is created but the save fails, the command exits 1 with the save's error. The output still carries `proposal_id`, `created: true`, `saved: false`, and the proposal's latest revision ID, and the error says how to finish:

  > Created `inventory@p-101`, but saving its first revision failed: <GraphOS's message>. Run `rover proposal update inventory@p-101 --base-revision rev-1a… …` with the same subgraphs to finish, or re-run this command if you passed `--key`.

  With `--key`, re-running finishes the job by FR32.
- **FR37**: The first revision is saved, waited on, and reported like any other: FR47's git context, FR48's waiting with `--no-wait` and `--wait-timeout-seconds`, FR49's exit codes, and FR50's side effects all apply to `create`. A no-op under FR32 follows FR49 as FR42's no-op does.
- **FR38**: The JSON payload is:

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

  `key` is `null` when `--key` wasn't given. `revision_id` is the proposal's latest revision: the one just saved, or, when nothing was saved, the latest revision Rover read. A later `update` names it as its base revision. The save fields have FR51's shapes and meanings.

### 3.6 Saving a revision (G3, §5.3, §5.4, §5.6, §5.8)

- **FR39**: `rover proposal update <PROPOSAL_REF>` must save one or more local subgraph schemas to the proposal as a new revision. It requires:
  - `--base-revision <REVISION_ID>`: the revision the caller read and is replacing;
  - `--summary <TEXT>`: the revision summary shown in Studio;
  - and the subgraphs to save, in exactly one of two forms:
    - **One subgraph:** `--name <SUBGRAPH>` and `--schema <PATH>`, with optional `--routing-url <URL>`, taken exactly as `rover subgraph publish` takes them. `--schema` takes a path or `-` for stdin (FR4).
    - **Several subgraphs:** `--config <SUPERGRAPH_CONFIG>`, a supergraph config file read exactly as `rover supergraph compose` reads it, including environment-variable expansion and `-` for stdin (FR4). Relative `schema.file` paths resolve against the config file's directory, or the working directory when the config is read from stdin, as they do for `supergraph compose`. `--subgraph <NAME>`, repeatable, limits the save to those subgraphs; without it, every eligible subgraph in the file is saved (FR40).

  A subgraph the save doesn't include keeps its schema from the base revision. `update`, `create`, and `merge-source` have no option for a revision identifier; the git context (FR47) identifies the commit.
- **FR40**: With `--config`, a subgraph is eligible when its schema comes from a local file (`schema.file`) or inline SDL (`schema.sdl`). Each eligible subgraph's `routing_url` is saved with it. Without a `routing_url`, the subgraph keeps the routing URL it has in the proposal. A subgraph whose schema comes from a graph ref or from introspecting a running subgraph isn't eligible and is skipped. Rover reports each skipped subgraph on stderr and in `data.skipped_subgraphs`:

  > Skipped `reviews`: its schema comes from `inventory@current`, not a local file. Only local schemas are saved to a proposal.

  The config's `federation_version` is ignored. The proposal's federation version is GraphOS's.
- **FR41**: These are usage errors, reported before any request:
  - a missing required option;
  - `--config` given together with `--name`, `--schema`, or `--routing-url`;
  - `--name` without `--schema`, or the other way round;
  - `--subgraph` without `--config`;
  - a `--subgraph` name that isn't in the config, or that isn't eligible;
  - a config with no eligible subgraph left to save;
  - an unreadable schema or config file, or `-` passed to more than one option (FR4).
- **FR42**: **No-op.** If every subgraph being saved already matches the latest revision in schema and routing URL (§2), Rover must save nothing and report `saved: false` with the latest revision's ID and check state, whether or not the latest revision is the base revision. Only the subgraphs being saved are compared. Text output:

  > No changes to save: `products` already matches the latest revision (`rev-9f…`) of `inventory@p-101`.

- **FR43**: **Concurrent revision.** If the base revision isn't the latest and FR42 didn't apply, Rover must fail with the revision-out-of-date error, reason `concurrent_revision` (§3.15), save nothing, and never retry on its own. GraphOS enforces this too; Rover's own check before saving gives the error its detail. The error names both revisions and who saved the newer one:

  > `inventory@p-101` has a newer revision (`rev-b2…`, saved by Ada Lovelace at 2026-12-01T11:02:00Z) than `rev-9f…`. Nothing was saved. Run `rover proposal describe inventory@p-101` to see it, then retry with `--base-revision rev-b2…` if you still want to save.

  The JSON error carries `base_revision_id`, `latest_revision_id`, and the newer revision's author as fields.
- **FR44**: A save whose base revision GraphOS doesn't yet report as usable, as can happen just after a proposal is created, fails without saving, as an unclassified error whose message says to retry shortly; Rover first reads the revision once more. A save whose base revision is no longer the latest fails as FR43 describes.
- **FR45**: A proposal in `closed` or `implemented` can't take a revision. Rover reports GraphOS's refusal with the status error of §3.15. A proposal in `approved` can take one. Whether the new revision dismisses the earlier approvals and returns the proposal to `open` is a graph setting GraphOS applies and Rover can't read, so Rover never claims either outcome in advance. It reports the status GraphOS returns after the save (FR51), and a review of the earlier revision is reported as not for the latest revision (FR17).
- **FR46**: **Precedence.** `update` checks in this order, and the first that applies decides the outcome: usage errors (FR41); the no-op (FR42); the concurrent revision (FR43); then GraphOS's refusals, including a base revision not yet usable (FR44) and a status that can't take a revision (FR45). A save whose subgraphs already match therefore reports `saved: false` and exits as FR49 describes for a no-op, even on a `closed` proposal, and `data.status` shows `closed`. `create` and `merge-source` follow the same order for their saves.
- **FR47**: Rover must attach the same git context to the revision that `rover subgraph publish` attaches to a publish, detected the same way, so a reviewer can trace a revision to its commit.
- **FR48**: **Waiting.** By default, after saving, Rover waits for the revision's composition and checks to finish, up to the checks timeout Rover already applies to `rover subgraph check`, and reports the final result. `--wait-timeout-seconds <N>` overrides the limit for this call, and `--no-wait` returns as soon as the revision is saved. Rover never waits for a review.
- **FR49**: **Exit codes.**

  | Outcome | Exit |
  |---|---|
  | Revision saved, or nothing to save (FR42), and checks passed | 0 |
  | Any error; no revision saved | 1 |
  | Usage error, reported as for any Rover command | 2 |
  | Revision saved and composed; checks failed | 3 |
  | Revision saved; checks still pending when Rover returned (`--no-wait`, or the limit passed) | 4 |
  | Revision saved; it didn't compose | 5 |

  For FR42's no-op, the exit code follows the latest revision's check state by the same table. In each saved case `data.success` is `true` and `data.saved` tells a caller a revision exists; `check_state` tells them its outcome. A no-op on a revision with no checks reports `not_run` and exits 0.
- **FR50**: **Side effects.** On a saved revision, text output must state:

  > Saved revision `rev-c3…` to `inventory@p-101`. Routers running against the proposal's variant now serve it.

  The help text for `update` must say the same. When the status after the save differs from the status before, text output also says so, for example "The proposal moved from `approved` to `open`."
- **FR51**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "graph_id": "inventory",
      "saved": true,
      "status": "open",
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

  `status` is the proposal's status after the save, read from GraphOS, and is the current status when nothing was saved. `checks` and `launch` have FR20's shape. `waited_seconds` is `0` with `--no-wait`. `skipped_subgraphs[].source` is `graph_ref` or `introspection`, and the field is `[]` when nothing was skipped (FR40). `side_effects` is `[]` when nothing was saved. `side_effects` is an open list: a command may gain values later, so consumers must ignore values they don't know. A save that changes the proposal's status, as FR45 describes, adds `status_changed`. Every `side_effects` value is documented with the command.

### 3.7 Bringing in the source variant's changes (goal 10)

- **FR52**: `rover proposal merge-source <PROPOSAL_REF> --base-revision <REVISION_ID>` must bring the source variant's changes since the proposal's merge base into the proposal, as Studio's Pull changes and Save merge do. Rover reads GraphOS's merge result, a three-way merge of the proposal's current schemas, the source variant's current schemas, and the merge base, and saves the merged schemas as a merge revision. Rover never merges schemas itself. `--summary <TEXT>` is optional and defaults to `Merge from <GRAPH_ID>@<SOURCE_VARIANT>`.
- **FR53**: **Already up to date.** If GraphOS reports nothing to bring in, Rover saves nothing, reports `saved: false`, and exits 0:

  > `inventory@p-101` is already up to date with `inventory@current`.

  Rover asks GraphOS even when `source_variant_changed` (FR16) is `false` or `null`; GraphOS decides, not the flag.
- **FR54**: The base revision and status rules of `update` apply: FR43's concurrent-revision error, with the same no-retry rule, and FR45's refusal of a `closed` or `implemented` proposal.
- **FR55**: **Conflicts.** If GraphOS's merge result reports conflicts, Rover saves nothing and fails with the merge-conflict error (§3.15). The error lists each conflict GraphOS reports, with its subgraph, schema coordinate, and message, and says how to resolve them:

  > `products` has 2 conflicts between `inventory@p-101` and `inventory@current`: `Product.weight`: <GraphOS's message>; `Product.dimensions`: <GraphOS's message>. Nothing was saved. Resolve them and run again with the result: `rover proposal merge-source inventory@p-101 --base-revision rev-9f… --name products --schema <PATH>`. To start from GraphOS's partial merge, first run the same command with `--write-merged <DIR>` and no schema options.

  `data.conflicts` is a list of `{ "subgraph", "coordinate", "message" }`. `coordinate` is `null` when GraphOS reports no location.
- **FR56**: **Starting a resolution.** With `--write-merged <DIR>`, Rover saves nothing, so it can't be combined with schema inputs: passing both is a usage error, reported before any request. It writes GraphOS's partial merge for each conflicting subgraph to `<DIR>/<NAME>.graphql`, creating the directory if needed, and reports the conflicts as FR55 does, with each file's path in `data.written_files`. It exits 1 with the merge-conflict error when there are conflicts, and 0 with `saved: false` when there are none. If a file Rover would write already exists, Rover writes none of the files, fails with the output-exists error (§3.15), and lists the files that exist, unless `--force` is given, so a caller's edited schemas aren't overwritten. Rover learns which subgraphs conflict from GraphOS's merge result, so this check runs after that request and before anything is written. The caller edits the files and passes them back as FR57 describes.
- **FR57**: **Resolutions.** A caller resolves conflicts by passing schemas in `update`'s two forms (FR39): `--name`/`--schema`/`--routing-url` for one subgraph, or `--config` with `--subgraph` for several. FR40's eligibility rules and FR41's usage errors apply. A supplied schema replaces GraphOS's partial merge for that subgraph. A schema is accepted only for a subgraph GraphOS reports in conflict. A schema for any other subgraph is refused with the subgraph-input-doesn't-apply error, reason `not_in_conflict` (§3.15), and nothing is saved, so `merge-source` can't be used to make proposal changes that skip `update`. If some conflicts are left unresolved, FR55's error is reported again for just those, and nothing is saved.
- **FR58**: Waiting, exit codes, side effects, and git context work as for `update` (FR47–FR50), applied to the merge revision. The side-effect text is:

  > Saved merge revision `rev-d4…` to `inventory@p-101`, bringing in changes from `inventory@current`. Routers running against the proposal's variant now serve it.

  Text output also says the caller's local files were not changed and names the command to refresh them:

  > Your local files were not changed. Run `rover subgraph fetch inventory@p-101` to update them.

- **FR59**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "graph_id": "inventory",
      "source_variant": "current",
      "saved": true,
      "status": "open",
      "revision_id": "rev-d4…",
      "base_revision_id": "rev-9f…",
      "is_merge": true,
      "merged_subgraphs": ["products", "reviews"],
      "resolved_subgraphs": ["products"],
      "conflicts": [],
      "composition": { "succeeded": true, "errors": [] },
      "launch": { "launch_id": "l-81…", "state": "completed" },
      "check_state": "passed",
      "checks": [],
      "waited_seconds": 180,
      "side_effects": ["proposal_variant_updated"],
      "skipped_subgraphs": [],
      "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home",
      "success": true
    },
    "error": null
  }
  ```

  `skipped_subgraphs` is as FR51 defines it. With `--dry-run`, `would_merge` says whether a merge would save a revision, and `previewed_changes` lists `{ "subgraph", "patch" }` for each subgraph it would change; both are absent otherwise. With `--write-merged`, `written_files` lists the paths written (FR56), and is absent otherwise. `merged_subgraphs` lists every subgraph GraphOS's merge result changed. `resolved_subgraphs` lists those whose schemas the caller supplied. `status` is as FR51 defines it. `checks` and `launch` have FR20's shape, and `side_effects` follows FR51.

- **FR103**: **Previewing.** With `--dry-run`, `rover proposal merge-source` reports what the merge would save and saves nothing. Rover reads GraphOS's merge result as FR52 describes and reports each subgraph the merge would change, with a patch of that change, and every conflict as FR55 does. It makes no change to any proposal and has no side effect visible to anyone else, so the proposal's latest revision is unchanged, no checks run, and no reviewer is notified. It exits 0 when the merge is clean, whether or not there is anything to bring in, and 1 with the merge-conflict error when there are conflicts, as without the option. In JSON, `data.saved` is `false` and `data.would_merge` is `true` when the merge would save a revision, and `false` otherwise. The text output says that nothing was saved and names the command to run without `--dry-run`. `--base-revision` is required, as FR52 requires, so the same command works with the option removed. `--dry-run` may be combined with `--write-merged`, which then writes the partial merges as FR56 describes. It can't be combined with schema inputs, because it saves nothing for them to resolve, and passing both is a usage error, reported before any request. The preview is a point in time: the source variant can change before the merge runs, so the help text says a merge may differ from its preview.

### 3.8 Rewording the title and description (G4)

- **FR60**: `rover proposal reword <PROPOSAL_REF>` accepts `--title <TITLE>` and `--description <TEXT>`. At least one is required. `--description` replaces the whole description with the given text, as FR30 describes it: plain text for reviewers, not parsed by Rover, not a patch, and never a schema change. Schema changes are saved with `update`.
- **FR61**: Title and description are separate changes in GraphOS. If one succeeds and the other fails, Rover reports which applied: `data.updated_fields` lists the fields that changed, `title` and `description` today, and may name more later; `data.success` is `false`, the exit code is 1, and `error` describes the failed change. Re-running the command is safe: setting a field to its current value changes nothing.

  The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "updated_fields": ["title"],
      "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home",
      "success": true
    },
    "error": null
  }
  ```

  A field not given is reported as not updated.

### 3.9 Changing status (G4, §5.6)

- **FR62**: `rover proposal set-status <PROPOSAL_REF> <STATUS>` accepts `draft`, `open`, or `closed`. `approved` or `implemented` fails with the status error of §3.15, changing nothing, with this text:

  > Rover can't set a proposal to `approved`. GraphOS sets it when the proposal has the approvals the graph requires. To record your approval, run `rover proposal review inventory@p-101 --revision <REVISION_ID> --approve`, using the latest revision ID from `rover proposal describe inventory@p-101`.

  > Rover can't set a proposal to `implemented`. GraphOS sets it when the proposal's changes are published to `inventory@current`, the graph's implementation variant. To publish them, run `rover subgraph publish inventory@current --name <SUBGRAPH> --schema <PATH>`.

  Both exit 1 and change nothing. The `approved` refusal makes no request. Its message uses the proposal reference as given and makes no request, so it doesn't fill in the revision ID. For the `implemented` message, Rover reads the proposal's implementation variant, the graph's setting or else the proposal's source variant, only to name it; if that read fails, it uses the generic form of FR102.
- **FR63**: Rover follows GraphOS's transition rules and adds none. A transition GraphOS refuses fails with the status error of §3.15, naming the current status and the requested one.
- **FR64**: Setting the status the proposal already has changes nothing, exits 0, and reports `changed: false`.
- **FR65**: Moving to `open` must state its side effect in text output and help text:

  > `inventory@p-101` is open for feedback. GraphOS assigns the graph's default reviewers. To ask specific people, run `rover proposal reviewers update inventory@p-101`.

  JSON: `side_effects` contains `default_reviewers_assigned`.
- **FR66**: The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "previous_status": "draft",
      "status": "open",
      "changed": true,
      "side_effects": ["default_reviewers_assigned"],
      "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home",
      "success": true
    },
    "error": null
  }
  ```

### 3.10 Finding reviewers (G5)

- **FR67**: `rover proposal reviewers list <GRAPH_ID>` must list the members of the graph's organization, who are the people that can be requested as reviewers. Each entry carries the user ID, name, email, organization role, and whether the user is one of the graph's default reviewers. Entries are sorted by name. `--search <TEXT>` keeps members whose name or email contains the text, ignoring case. `--limit <N>`, default 25, at most 50 as for `list` (FR8), caps the entries reported; `total_count` is the number matching, and text output says when entries were left out.
- **FR68**: **Access.** Whether the credential may read the organization's members is GraphOS's decision. If GraphOS refuses, the command fails with E033, reason `permission_denied`, carrying GraphOS's message and a way forward:

  > Can't list the members of `inventory`'s organization: <GraphOS's message>. The current credential may not be able to read organization members; graph, variant, and subgraph API keys can't. Run this with your own credential (`rover auth login` or a personal API key), or copy reviewers' user IDs from GraphOS Studio. `rover proposal reviewers update` accepts user IDs with any credential GraphOS allows.

  The note about API keys restates GraphOS's documented key permissions; Rover doesn't check the credential type itself (FR89).
- **FR69**: Text output is a table with ID, name, email, role, and default-reviewer columns. The JSON payload is:

  ```json
  {
    "json_version": "1",
    "data": {
      "graph_id": "inventory",
      "members": [
        { "user_id": "user-456", "name": "Ada Lovelace", "email": "ada@example.com", "role": "contributor", "default_reviewer": true }
      ],
      "total_count": 1,
      "success": true
    },
    "error": null
  }
  ```

  `role` is the lowercase organization role GraphOS reports.

### 3.11 Managing reviewers (G5, G8, §5.6)

- **FR70**: `rover proposal reviewers update <PROPOSAL_REF>` accepts `--add <USER_ID>` and `--remove <USER_ID>`, each repeatable. At least one is required. A user ID in both is a usage error. Its help text names `rover proposal reviewers list` as the way to find user IDs.
- **FR71**: Adding a user already requested, or removing one not requested, is not an error and changes nothing for that user. Rover doesn't report whether a given ID actually changed anything, because it can't read requested reviewers before FR99's dependency lands.
- **FR72**: Text output says what Rover asked GraphOS to do, whatever the proposal's status, `draft` included:

  > Asked GraphOS to request review from 2 people on `inventory@p-101`.

  Removals are reported the same way ("Asked GraphOS to remove 1 person as a reviewer…").

- **FR73**: The help text must say that a requested reviewer must be a member of the organization, and that GraphOS decides who may request reviewers.
- **FR74**: The JSON payload carries `proposal_id`, `add` and `remove` (the user IDs Rover asked GraphOS to add and remove, exactly as given) and `url`. Once FR18 ships, a caller confirms the result with `describe`.

  ```json
  {
    "json_version": "1",
    "data": {
      "proposal_id": "p-101",
      "add": ["user-456", "user-789"],
      "remove": [],
      "url": "https://studio.apollographql.com/graph/inventory/proposal/p-101/home",
      "success": true
    },
    "error": null
  }
  ```

### 3.12 Reviewing (G5, §5.1, §5.3)

- **FR75**: `rover proposal review <PROPOSAL_REF> --revision <REVISION_ID>` requires exactly one of `--approve` or `--reject`, and accepts `--comment <TEXT>`: one free-text comment on the review as a whole. Comments on specific lines of a schema are deferred. `--revision` is required.
- **FR76**: **Stale revision.** Immediately before submitting, Rover must read the proposal's latest revision. If it isn't `--revision`, Rover fails with the revision-out-of-date error, reason `stale_review` (§3.15), and records nothing:

  > `rev-9f…` is no longer the latest revision of `inventory@p-101`; `rev-b2…` is. Nothing was recorded. Review `rev-b2…` with `rover proposal describe inventory@p-101`, then pass `--revision rev-b2…`.

  The help text must say the check narrows but doesn't close the window in which a new revision can be saved (§6).
- **FR77**: **Failed checks.** When approving a revision whose check state is `failed`, Rover must name the failed check tasks and require confirmation:
  - In an interactive terminal, with text output and without `--confirm-failed-checks`, Rover prompts:

    > Checks failed on `rev-9f…`: operations, lint. Approving counts toward the approvals this proposal needs, and can make it approved. Approve anyway? [y/N]

    Anything but `y` or `yes` cancels: nothing is recorded and the command exits 1 with the confirmation error, reason `failed_checks`.
  - Otherwise — not a terminal, or `--format json` — without `--confirm-failed-checks`, Rover fails with the confirmation-required error, reason `failed_checks` (§3.15), before any write, listing the failed tasks in `error.details.failed_checks` and naming the option:

    > Checks failed on `rev-9f…`: operations, lint. Nothing was recorded. To approve anyway, pass `--confirm-failed-checks`.

  - `--confirm-failed-checks` approves without prompting.
- **FR78**: **Checks not passed yet.** When approving a revision whose check state is `pending` or `not_run`, Rover must fail with the confirmation-required error, reason `checks_not_passed` (§3.15), unless `--ignore-pending-checks` is given — in a terminal too, with no prompt:

  > Checks are still running on `rev-9f…`. Nothing was recorded. Wait for them with `rover proposal describe inventory@p-101`, then try again. To approve now, pass `--ignore-pending-checks`: the approval counts toward the approvals this proposal needs immediately, whatever the checks later find.

  For `not_run` the first sentence is "Checks didn't run on `rev-9f…`." and the suggestion is to re-run them in Studio. The JSON error carries `check_state`. The help text for `--ignore-pending-checks` must say it covers checks that are still running and checks that didn't run.
- **FR79**: An approval made with `--ignore-pending-checks` must repeat the warning in its output, in text and as `data.warnings`, so the risk is on record wherever the output ends up. If checks turn out to have failed, `--ignore-pending-checks` alone doesn't also confirm them: a revision whose check state is `failed` at submit time needs `--confirm-failed-checks`.
- **FR80**: `--reject` requires no confirmation and is subject to FR76 only.
- **FR81**: GraphOS's reviewer rules apply unchanged, including when it lets an author review. A caller GraphOS refuses, because they aren't a requested reviewer or because of its other reviewer rules, gets the permission error of §3.15 with GraphOS's message. A credential that can't be a requested reviewer, such as a graph API key, is refused the same way.
- **FR82**: Submitting a review again replaces the caller's earlier review, as GraphOS does. Running the same command twice leaves one review.
- **FR83**: An approval must state its effect, and whether it made the proposal approved:

  > Approved `rev-9f…` of `inventory@p-101` as Grace Hopper. The proposal is now approved.

  or "The proposal needs more approvals before it's approved." The help text must say an approval is recorded as the credential owner's and counts toward the graph's required approvals. GraphOS doesn't expose the approvals a proposal has or needs, so the output leaves out the counts (`approvals` and `approvals_required`) until it does, and adds them then, as FR94 allows; it doesn't report `null`.
- **FR84**: The JSON payload is:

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

### 3.13 Publishing (G6)

- **FR85**: Rover doesn't change `rover subgraph publish` or `rover graph publish`: their output doesn't report proposals, and no command creates, updates, or changes a proposal as a side effect. Whether a publish implemented a proposal is read with `describe` (FR19), which reports what GraphOS has matched so far.

### 3.14 Help text and discoverability (G9, §5.9)

- **FR86**: Every command's help text must describe what it does, every option, whether it reads or writes, its side effects (FR50, FR58, FR65, FR83).
- **FR87**: The help text for `proposal` must describe the editing workflow end to end: `list` or `create`, `describe` for the latest revision, `diff` to see its changes as a patch, `rover subgraph fetch <GRAPH_ID>@<PROPOSAL_ID>` to get the schemas, local editing with `rover supergraph compose` and `rover subgraph lint`, and `update` to save.
- **FR88**: The documentation for `rover subgraph fetch` and `rover subgraph publish` must stop saying that proposals can only be edited in Studio, and point to `rover proposal update`.

### 3.15 Errors (§5.3, G8)

- **FR89**: Rover must not evaluate roles, credential types, authorship, reviewer requests, or plan entitlement itself. GraphOS decides all of these, the same way for every credential Rover supports. Rover's only checks of its own about who may do what are FR76–FR78, which refuse a review GraphOS would accept. Its other checks (FR31, FR42, FR43, FR57, FR62) concern the caller's input and the state Rover read, never who the caller is.
- **FR90**: Every failure has a stable error code, surfaced as `error.code` in JSON output and in the printed error, and documented in the generated error reference. Failures of the same kind share a code, reusing one Rover already has where it fits, and a stable `error.details.reason` tells them apart. The message differs per failure. GraphOS reports only not-found, permission, validation, and proposal-creation errors, so the codes and reasons marked † are inferred from what Rover read just before the write (FR91).

  | Error | Code | `details.reason` |
  |---|---|---|
  | Permission | existing E033 | `permission_denied` (GraphOS refused, FR92); `not_requested_reviewer` † (FR81) |
  | Confirmation required | existing E062 | `failed_checks` (FR77); `checks_not_passed` (FR78) |
  | Subgraph not found | existing E009 | none (FR26) |
  | Composition failed | existing E027 | none. A revision saved but didn't compose: FR49's exit 5, with `data.saved: true` |
  | Proposal lookup | new | `not_found`; `ambiguous_key` (FR32) |
  | Revision out of date | new | `concurrent_revision` † (FR43); `existing_proposal` (FR32); `stale_review` (FR76) |
  | Status can't take this action | new | none † (FR45, FR54, FR63); also FR62's refusals of `approved` and `implemented` |
  | Merge conflict | new | none (FR55) |
  | Output exists | new | none (FR56) |
  | Subgraph input doesn't apply | new | `no_changes` (FR31); `not_in_conflict` (FR57) |

  A plan that doesn't include proposals is refused by GraphOS as an ordinary permission error and is reported as E033 `permission_denied` with GraphOS's message. A refusal to create a proposal from a monograph or contract variant is reported unclassified. A GraphOS refusal Rover can't classify is reported as Rover reports any other GraphOS error, with GraphOS's message unchanged and no proposal-specific code. E062's documentation is generalized to cover any action that needs an explicit confirmation, not only `auth grants revoke`.
- **FR91**: Rover infers anything marked † only from state it has read, never from GraphOS's message text:
  - **Concurrent revision**: the latest revision Rover read just before saving isn't the base revision, or GraphOS refused the save and the latest revision Rover reads after the refusal isn't the base revision.
  - **Status can't take the action**: GraphOS refused, and the status Rover read before the write is `closed` or `implemented` for `update` or `merge-source`, or the requested transition for `set-status`.
  - **Reviewer rules**: "Not a requested reviewer" is inferred only when GraphOS refused a review, requested reviewers can be read (FR18), and the caller isn't among them; until then that refusal is E033 with `permission_denied`, or unclassified, with GraphOS's message. Rover has nothing to tell an author's refusal from any other permission refusal, so it is reported as `permission_denied` with GraphOS's message.
- **FR92**: A permission refusal must name the action and the graph, and carry GraphOS's message unchanged:

  > You don't have permission to create proposals on graph `inventory`: <GraphOS's message>. Run `rover auth whoami` to see which credential Rover used.

- **FR93**: Usage errors are reported the same way Rover reports any invalid argument and are always detected before any request.
- **FR94**: Every command supports `--format json` through the standard `{"json_version", "data", "error"}` envelope. Every timestamp is an RFC 3339 string in UTC. Statuses, decisions, and check states are the lowercase values in §2. Outcomes are fields, never only text in a message. Fields may be added to any payload later without changing `json_version`, so consumers ignore fields they don't know. `describe` is the exception FR19 describes: it gains only the fields FR19 names.

### 3.16 Non-interactive behavior (§5.1)

- **FR95**: No proposal command opens a browser.
- **FR96**: FR77's prompt is the only prompt any proposal command shows, and only in an interactive terminal with text output. No command waits for keyboard input otherwise.
- **FR97**: Every input can be given by option or file; credentials and other global settings also come from the environment, as for every Rover command. A missing required input is an immediate usage error naming it.

### 3.17 Availability while an API dependency is open

- **FR98**: A release must not advertise in `--help` or documentation any command, option, or field from this spec that it doesn't implement. PRD §7's sequencing applies. The first release ships `list`, `describe`, `diff`, `create`, and `update` (§3.2–§3.6), with §3.13–§3.16 for those commands. The second ships `reword`, `set-status`, `reviewers list`, `reviewers update`, and `review` (§3.8–§3.12). `merge-source` (§3.7) ships when FR100's dependency lands. Neither `--help` nor documentation lists a command before the release that ships it.
- **FR99**: FR18 depends on the public Platform API reporting a proposal's requested reviewers (§7). Until it does, `describe`'s output has no `requested_reviewers` field and no requested-reviewers section in text output. The field is left out, not set to `null`, and Rover doesn't advertise it. This doesn't hold back any other part of `describe`.
- **FR100**: §3.7 depends on the public Platform API exposing GraphOS's proposal merge (§7). Until it does, Rover doesn't ship `merge-source`, FR16 keeps the Studio wording, and FR23 drops its last sentence. `merge-source` ships on its own once the dependency lands, per PRD §7.
- **FR101**: `--key` (FR32–FR34) depends on the public Platform API storing a creation key on a proposal and filtering proposals by it (§7). Until it does, `create` has no `--key` option, its JSON payload has no `key` field (left out, not `null`), and its help text says that a retried `create` can create a duplicate proposal, so a caller should keep the proposal ID from the first run. FR36's message drops its hint to re-run with `--key`. The `ambiguous_key` reason ships with `--key`.
- **FR102**: FR62's named variant and `describe`'s `implementation_variant` depend on the public Platform API exposing the graph's implementation variant (§7). Until it does, FR62's `implemented` message makes no request and uses this generic form, and `describe` has no `implementation_variant` field. The field is left out, not set to `null`, and Rover doesn't advertise it. It's added when the dependency lands, as FR19 allows:

  > Rover can't set a proposal to `implemented`. GraphOS sets it when the proposal's changes are published to the graph's implementation variant, which is the proposal's source variant unless the graph sets another. To publish them, run `rover subgraph publish <GRAPH_ID>@<VARIANT> --name <SUBGRAPH> --schema <PATH>` against that variant.


## 4. Acceptance criteria

**An agent creates a proposal and saves a revision from files**
Given a graph `inventory` with a `products` subgraph on `current`, when `rover proposal create inventory@current --title "Add Product.weight" --name products --schema ./products.graphql --format json` runs with a `products.graphql` that adds `Product.weight`, then it waits for checks, `data.created` is `true`, `data.status` is `draft`, `data.saved` is `true`, `data.revision_id` is set, `data.check_state` is `passed`, and the exit code is 0. When `rover proposal update inventory@p-101 --base-revision <that id> --summary "Add weight docs" --name products --schema ./products.graphql --format json` later runs with a changed file, then `data.saved` is `true`.

**Create is safe to retry with a key, once `--key` ships (FR101)**
Given `p-101` was created by `create ... --key https://github.com/acme/inventory/pull/42`, when the same command runs again, then `data.created` is `false`, `data.saved` is `false`, `data.proposal_id` is `p-101`, and the graph has one proposal carrying that key. Given a first run that created `p-101` but failed to save its revision, when the same command runs again, then `data.created` is `false`, `data.saved` is `true`, and the graph still has one proposal carrying that key. When it runs without `--key`, then a second proposal is created. Given `p-101` was created with that key and someone later saved `rev-b2…`, when the command runs again with different schemas, then it exits 1 with the revision-out-of-date code, `details.reason` `existing_proposal`, and `data.revision_id` `rev-b2…`, and nothing is saved.

**Creating with no changes creates nothing**
Given `products.graphql` matches `products` on `inventory@current`, when `rover proposal create inventory@current --title "…" --name products --schema ./products.graphql` runs, then it exits 1 with the subgraph-input-doesn't-apply code and `details.reason` `no_changes` and no proposal is created.

**A retried update after a timeout is a no-op**
Given an `update` that saved `rev-c3…` on the server but whose caller timed out, when the same command runs again with the same `--base-revision rev-9f…`, then nothing is saved, `data.saved` is `false`, `data.revision_id` is `rev-c3…`, and no concurrent-revision error is reported.

**A genuine concurrent revision fails**
Given someone saved `rev-b2…` in Studio with a different `products` schema after the caller read `rev-9f…`, when `update` runs with `--base-revision rev-9f…`, then it exits 1 with the revision-out-of-date code and `details.reason` `concurrent_revision`, `error` names `rev-b2…` and its author, and the proposal's latest revision is still `rev-b2…`.

**Saving only some subgraphs compares only those**
Given a proposal changing `products` and `reviews`, when `update` saves only `products` with a schema matching the latest revision's `products`, then nothing is saved, even if the caller's local `reviews` differs.

**Saving several subgraphs from the config you composed with**
Given a `supergraph.yaml` whose `products` and `reviews` come from local files and whose `accounts` comes from `inventory@current`, when `rover proposal update inventory@p-101 --base-revision rev-9f… --summary "…" --config supergraph.yaml --format json` runs, then one revision saves `products` and `reviews`, and `data.skipped_subgraphs` names `accounts` with source `graph_ref`. When it runs with `--subgraph accounts`, then it's a usage error and no request is made.

**Pending checks are their own outcome**
When `update ... --no-wait --format json` saves a revision, then `data.check_state` is `pending` and the exit code is 4. When checks later fail and `update` runs with `--wait-timeout-seconds 600`, then the exit code is 3.

**Describe reports upstream-change tracking honestly**
Given a proposal created 2024-06-01, when `describe --format json` runs, then `data.source_variant_changed` is `null` and text output shows `Unknown (proposal predates upstream-change tracking)`.

**Describe shows implementation**
Given a proposal one of whose two changes was published to `current` in launch `l-80…`, when `describe --format json` runs, then `data.implementation.state` is `partial` and `data.implementation.changes` names that change and `l-80…`.

**The diff is a patch an editor can open**
Given `inventory@p-101` adds `Product.weight` to `products`, when `rover proposal diff inventory@p-101 --output p-101.patch` runs in a directory where `rover subgraph fetch inventory@current --name products --output products.graphql` already ran, then `p-101.patch` applies cleanly with standard patch tooling and adds the `weight` field. When the source variant has changed since the proposal was created, the stderr warning is printed and the patch file is still valid.

**Review lands only on the revision read**
Given a reviewer's agent described `rev-9f…` and a new revision `rev-b2…` was saved before the person confirmed, when `review inventory@p-101 --revision rev-9f… --approve` runs, then it exits 1 with the revision-out-of-date code and `details.reason` `stale_review` and no review is recorded.

**Failed checks need confirmation, never silently**
Given `rev-9f…`'s operations check failed, when `review ... --approve --format json` runs, then it exits 1 with the confirmation-required code and `details.reason` `failed_checks`, `error.details.failed_checks` lists `operations`, and no review is recorded. When it runs again with `--confirm-failed-checks`, then the approval is recorded.

**Pending checks block approval even in a terminal**
Given checks on `rev-9f…` are still running, when `review ... --approve` runs in an interactive terminal, then there's no prompt, it exits 1 with the confirmation-required code and `details.reason` `checks_not_passed`, and nothing is recorded. With `--ignore-pending-checks`, the approval is recorded and the output repeats the warning in `data.warnings`.

**Rejecting needs no confirmation**
Given `rev-9f…`'s checks failed, when `review ... --reject --comment "Needs a default"` runs outside a terminal, then the rejection is recorded and the exit code is 0.

**Reviewing with a graph API key is refused by GraphOS**
Given `APOLLO_KEY` holds a graph API key, which can't be a requested reviewer, when `review ... --approve` runs, then it exits 1 with the permission code, `details.reason` `permission_denied` (`not_requested_reviewer` once requested reviewers can be read, FR91), and GraphOS's message, and no review is recorded.

**Reaching approved and implemented from Rover**
Given a proposal opened with `set-status ... open`, when the last required reviewer runs `review ... --approve`, then `data.became_approved` is `true`. When its change is then published to the implementation variant with `rover subgraph publish inventory@current --name products --schema ./products.graphql`, then once GraphOS has matched the launch, `describe inventory@p-101 --format json` reports `status` `implemented` and `implementation.state` `full`.

**Approved and implemented can't be set directly**
When `set-status inventory@p-101 approved` runs, then it exits 1 with the status error, no request is made, and nothing changes.

**Merging brings upstream changes in**
Given `inventory@current` added `Review.rating` after `p-101` branched, and `p-101` doesn't touch `reviews`, when `rover proposal merge-source inventory@p-101 --base-revision rev-9f… --format json` runs, then `data.saved` and `data.is_merge` are `true`. `describe` then reports `source_variant_changed: false`, and `diff` shows only `Product.weight`, with no warning.

**A merge can be previewed**
Given `inventory@current` added `Review.rating` after `p-101` branched, when `rover proposal merge-source inventory@p-101 --base-revision rev-9f… --dry-run --format json` runs, then `data.saved` is `false`, `data.would_merge` is `true`, `data.previewed_changes` names the changed subgraph with its patch, the exit code is 0, and the proposal's latest revision is still `rev-9f…`. Given a conflict, when the same command runs, then it exits 1 with the merge-conflict code and nothing is saved. When it runs with a `--schema` input, then it's a usage error and no request is made.

**A merge conflict needs a resolution**
Given both `p-101` and `inventory@current` changed `products` in ways GraphOS can't merge, when `merge-source` runs with no schemas, then it exits 1 with the merge-conflict code, `data.conflicts` names `products`, and nothing is saved. When it runs again with `--name products --schema ./products.resolved.graphql`, then the merge revision is saved. When it runs with `--name reviews --schema ./reviews.graphql` instead, then it exits 1 with the subgraph-input-doesn't-apply code and `details.reason` `not_in_conflict` and nothing is saved. When it runs with `--write-merged ./merge`, then `./merge/products.graphql` holds GraphOS's partial merge, `data.written_files` names it, nothing is saved, and the exit code is 1.

**Finding a reviewer's ID**
When `rover proposal reviewers list inventory --search ada --format json` runs with a user credential, then `data.members` contains Ada's `user_id`, and `rover proposal reviewers update inventory@p-101 --add <that id>` requests her review. When the same `reviewers list` runs with a graph API key, then it exits 1 with the permission code, `details.reason` `permission_denied`, and the guidance to use a personal credential or Studio, and nothing changes.

**Reads never write**
For every `list`, `describe`, `diff`, and `reviewers list` invocation in this section, the proposal's `updated_at`, reviews, reviewers, and status are unchanged afterward.

## 5. Non-goals

Everything in PRD §6 applies. In addition:

- **No automatic retry of a concurrent revision.** Rover never rereads and resaves on the caller's behalf (§6).
- **No name or email resolution inside `reviewers update`.** It takes user IDs; `reviewers list`, with `--search`, is how a caller finds them (§3.10).
- **No agent marker.** Rover doesn't tag proposals, revisions, or reviews as agent-made (§6).
- **No new telemetry signal for agents.** Proposal commands are counted like any other command (§6).

## 6. Decisions

Decisions taken while drafting, resolving the PRD's "resolve in the spec" questions and its two pre-scoping questions as far as the spec can.

- **The noun is `proposal`** (FR1), matching `subgraph` and `graph`: every command but `list` acts on one proposal. `persisted-queries` is plural because it names a collection a command acts on as a whole, which proposals aren't.
- **A proposal is addressed as `<GRAPH_ID>@<PROPOSAL_ID>`** (FR1, FR6), the form `rover subgraph fetch` already accepts and the public docs already show. Reusing it means the editing workflow (FR87) uses one reference throughout.
- **Reviewer IDs come from `reviewers list`, not from email resolution inside `reviewers update`** (FR67–FR69). A separate read tells a caller up front whether its credential can see the organization's members, with a way forward if not, and keeps `reviewers update` working with IDs for any credential GraphOS allows. Both sit under a `reviewers` sub-noun, as `rover auth grants revoke` nests one.
- **Status and reviewers get their own verbs rather than options on `reword`** (FR1, FR3). Opening a proposal and requesting reviewers involve other people; title and description edits don't. Separate commands let a harness allow `reword` while asking before `set-status` or `reviewers update`, and avoid a partial failure where a title changed but the status didn't.
- **Duplicate proposals are avoided with a native creation key, and only that** (FR32–FR34), resolving the PRD's pre-scoping question. A key line in the description would work on today's API, but it puts a syntax Rover invented into human text that people can see, edit, or delete, and every lookup would have to page through proposals and read their descriptions. Title matching is fragile. An optional key stored at creation, with a filter to find proposals by it, is the small addition PRD §6 allows. Until it lands, `create` isn't retry-safe and callers keep the proposal ID from the first run (FR101); every other write is already retry-safe.
- **A keyed `create` never saves over an existing revision** (FR32). Re-running `create --key` on every CI push would otherwise overwrite whatever revision is latest, including one a reviewer saved in Studio, with no base revision to catch it. A keyed `create` only finishes what it started or reports that nothing changed; later changes go through `update`, which names its base revision. This also leaves existing approvals to the same rules as any `update`.
- **A concurrent revision fails; Rover never retries it** (FR43). The friendlier option, rereading and resaving when the newer revision didn't touch the subgraphs being saved, still produces a revision built on a base the caller never read, which is the merge-the-caller-didn't-intend risk the PRD names. Failing never loses work, and the error carries everything needed to retry deliberately. GraphOS rejects a save whose previous launch isn't the latest, so the check holds even between Rover's read and its write.
- **`update` waits for checks by default** (FR48), with `--no-wait`. One-call results are what agents need (PRD §5.8) and match how `subgraph publish` already waits for its launch. CI that wants speed opts out and gets a distinct exit code (FR49) rather than a false success.
- **Distinct exit codes for each saved outcome** (FR49). PRD §5.3 requires separating success, failure, saved-but-failed, and saved-but-pending. A saved revision that didn't compose gets its own code too, because "saved but didn't compose" is the case an agent most needs to tell apart from "nothing happened." The saved outcomes start at 3 because Rover already exits 2 for every usage error, and a CI script must be able to tell "bad flags, nothing saved" from "saved, checks failed".
- **Composition side effects are stated on every save** (FR50). Whether teams run routers against proposal variants is unknown; stating it costs one clause and is never wrong, while omitting it surprises exactly the teams it matters to.
- **`update` takes one subgraph the way `subgraph publish` does, and several through the supergraph config** (FR39, FR40). Splitting a name/path pair into repeatable options would mean pairing them by order, which an optional routing URL breaks. The editing workflow already composes locally with a supergraph config, so saving from the same file avoids a second way of listing subgraphs. Only local sources are saved. A graph-ref entry is usually the source variant or the proposal itself, and saving an introspected schema would make the revision depend on whatever happened to be running. Both are skipped visibly rather than silently.
- **A proposal is created with its first revision** (FR29, FR31). An empty proposal confuses reviewers, and GraphOS's proposals check has nothing to match against it. Taking schemas at creation also makes one command enough for CI and agents. The cost is two changes in GraphOS from one command; FR36 reports a partial failure explicitly, and `--key` makes a retry finish the job. With the schema as `create`'s input, the description is plain text given by option, so stdin is only ever a schema or config.
- **`merge-source` and `reword` are their own verbs, not options on `update`** (FR1, FR3). The three commands differ in input, outcome, and risk. `update` takes schemas and a base revision, and produces a revision with check results and exit codes 3 to 5. `reword` takes prose and produces none of that. `merge-source` takes no schemas except to resolve conflicts, and its merge comes from GraphOS, not from the caller's files. As options on one command, most options would be forbidden with most modes, so `--help` would list flags that don't apply together and a bad combination would be a runtime usage error instead of something the command line can't express. The split also suits agents and harnesses. An agent picks a verb by its name and description, and each verb here has a small set of options that are always meaningful, so a call is either well-formed or rejected before any request. A harness can also grant by verb: allow `reword` and `diff` freely, and ask a person before `update`, `merge-source`, or `set-status` (and allow `merge-source --dry-run` by matching the flag), which isn't possible if schema changes and prose changes share one command. Single-purpose verbs also keep each command's JSON output stable, with `saved` and `check_state` only where a revision is saved.
- **`merge-source` asks GraphOS to merge; Rover doesn't merge** (FR52, FR55). GraphOS's merge result gives Rover the three-way merge without needing each subgraph's schema at the merge base, which the API doesn't return, and saving with GraphOS's merge marker makes the revision count as a merge, so GraphOS compares against the new base. The caller resolves conflicts, as in Studio's merge editor, starting from GraphOS's partial merge if they like (`--write-merged`). The verb is `merge-source` because the name says the direction: the source variant goes into the proposal, and never the other way. Bare `merge` was rejected because beside a pull request it reads as landing the proposal in its source variant. The operation is like updating a branch with its base. It is not a rebase: earlier revisions stay, and the merge is a new revision on top. `pull` was rejected because it suggests fetching to local disk, `sync` because it reads as two-way, and `refresh` because it suggests re-reading local files. The command changes nothing on the caller's disk except with `--write-merged`, and the help text and the command table say so.
- **`merge-source` can preview with `--dry-run`** (FR103). Studio shows the merge before saving it. Rover's one-call form saves by default, as `update` does, so a CI job or agent gets a complete result without a confirmation step, and `--dry-run` restores the preview: conflicts and changes are visible before a revision exists that runs checks and is seen by reviewers. A preview isn't a guarantee, because the source variant can move before the real run.
- **Rover applies GraphOS's permissions as they are** (FR89), resolving the PRD's credential-types question. GraphOS decides by the caller's role on the graph, whether it authored the proposal, and whether it's a requested reviewer, not by credential type, so Rover checks none of these. Every credential Rover supports works the same way, including `rover auth login` grants, device-code grants, and client-credential pairs. A graph API key can create proposals and update the ones it created; only requested reviewers, who are always users, can review.
- **Publishing doesn't report implemented proposals** (FR85), resolving the PRD's question on timing. GraphOS matches a publish to proposals asynchronously, after the launch, with no signal that matching has finished, so Rover could never tell "no proposal was implemented" from "not matched yet". It also can't read which variant implements a graph's proposals. `describe` reports what GraphOS has matched, which is always correct. Publish-time reporting can follow if the Platform API reports a launch's implemented proposals and when matching is done.
- **A plan refusal is a permission error and a graph-type refusal is unclassified; neither gets a reason of its own** (FR90). GraphOS signals a missing plan as an ordinary permission error and doesn't expose the plan, so Rover reports it as E033 `permission_denied` with GraphOS's message, because it can't tell it from a role refusal without parsing message text. GraphOS's message already says what's wrong.
- **The base revision is required on `update` and `review`** (FR39, FR75). Making it optional would make the unsafe form the easy one. A caller always has it: `create` returns it and `describe` reports it.
- **Revisions carry git context like publishes** (FR47). Reviewers can trace a revision to a commit, and Rover already detects it for checks and publishes. Rover exposes no revision-identifier option; the commit is carried by the git context.
- **Agent attribution is the caller's** (§5). Rover can't tell an agent from a script and the PRD rules out detecting one. The summary, description, and review comment are already free text; Apollo's Rover agent skill should tell agents to say they made the change there.
- **Agent adoption is measured by the PRD's agent evaluations and the agent skill's own usage**, not by a new telemetry signal. Adding one would need its own review under the telemetry PRD's privacy rules and isn't needed to ship.
- **Rover uses the Platform API's terms for statuses, decisions, and check states**, lowercased (FR94), the same values the GraphOS MCP server's proposal tools are built on. The Rover team checks consistency with those tools by review when either changes; a shared test is out of proportion to the surface.
- **The stale-revision check is Rover's and is best-effort** (FR76). GraphOS accepts a review of an older revision. Rover narrows the window to the time between its read and its write, and the help text says so rather than promising more.
- **`--ignore-pending-checks` doesn't imply `--confirm-failed-checks`** (FR79). They acknowledge different risks, and a caller who overrode "not finished yet" hasn't seen which checks failed.
- **Requested reviewers are reported once the Platform API exposes them** (FR18, FR99). The public proposal type can update requested reviewers but doesn't report them. GraphOS already tracks them and Studio shows them, so exposing them is the kind of small addition PRD §6 allows, and it's tracked as a dependency rather than deferring that part of goal 1. Until it lands, `describe` ships without the field instead of waiting for it.
- **`diff` diffs against the source variant now, and says so** (FR21–FR23). The public Platform API returns a subgraph's schema only for a variant's current state. Launches record each subgraph's hash, not its schema. A revision does record its merge base, but only as a whole supergraph, so subgraph schemas at the branch point or at an earlier revision still can't be recovered. A diff against the current source variant is exact for proposals with no upstream changes, including any just brought up to date with `merge-source`, and is clearly flagged otherwise. The output carries only the patch so it can go straight into standard patch tooling.

## 7. Dependencies and open questions

- **Dependency: a native creation key in the public Platform API.** Creating a proposal accepts an optional caller-chosen key, listing proposals can filter by it, and ideally GraphOS enforcing one live proposal per key and source variant. Needed for `--key` (FR32–FR34, FR101). Raise it with the team that owns the API alongside the requested-reviewers and merge dependencies.
- **Dependency: exposing the graph's proposal implementation variant in the public Platform API.** GraphOS already has it; it needs tagging for the public API. Needed for FR62's named variant and `describe`'s `implementation_variant` (FR102). Raise it with the team that owns the API alongside the other dependencies.
- **Dependency: exposing requested reviewers in the public Platform API.** GraphOS already has them but marks them internal-only; they need tagging for the public API. Needed for FR18, so an agent can see who still needs to review. To be agreed with the team that owns the API and tracked as a dependency (PRD §6).
- **Dependency: exposing GraphOS's proposal merge in the public Platform API.** A proposal's merge result with its conflicts, and saving a revision as a merge, both already back Studio's Pull changes and Save merge; they need tagging for the public API. Needed for §3.7 (FR100). Raise them with the team that owns the API alongside the other dependencies.
- **Whether the API can return each subgraph's schema at the merge base, or as of any revision,** so `diff` could diff against the branch point or between two revisions. `merge-source` doesn't need it.

## 8. Test obligations

- Snapshot the text and JSON output of every command in this spec, including each error code and `details.reason` in FR90 and each exit code in FR49.
- Cover FR42's no-op against a base revision that is and isn't the latest, and FR43's conflict, with the Platform API stubbed.
- Cover FR76–FR79 for every combination of check state and override option, in and out of a terminal, and assert no write is attempted when Rover refuses.
- Cover FR32's three outcomes (none, one, more than one matching key), with and without changes to save on the existing proposal, FR31's nothing-to-propose refusal, and FR36's partial failure and its retry with `--key`, against a stubbed Platform API.
- Cover `merge-source --dry-run` for a clean merge, a merge with nothing to bring in, and conflicts, with and without `--write-merged`, and its refusal of schema inputs. Cover `merge-source` already up to date, merging cleanly, conflicting, `--write-merged` (with and without existing files and `--force`), resolving, a resolution for a subgraph not in conflict, and a concurrent revision, with the Platform API stubbed.
- Assert `list`, `describe`, `diff`, `reviewers list`, and `merge-source --dry-run` issue no mutating request.
- Apply `diff`'s output with standard patch tooling against fetched base files for a modified, an added, and a removed subgraph, and cover FR24's single re-read.
- Cover each inference in FR91, including a GraphOS refusal that matches none of them and is reported unclassified with GraphOS's message.
