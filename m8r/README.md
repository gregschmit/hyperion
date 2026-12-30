# m8r

m8r ("maintainer"): agentic repo maintainer automations using your personal development
environment.

m8r has one account, in its container, and sets it up the way you set up any computer of
yours: from your dotfiles repo, which says how to install the dotfiles and which tools there
are. m8r keeps those tools up to date, and its pages sign them in and clone your repos. It
runs your commands and prompts there on a schedule, in the repos that you name: to triage
issues, to review PRs/MRs, to develop, or for anything else. It keeps a watchlist of the
issues and PRs/MRs that you follow, which you, your agents and Claude Duet all keep current,
and gives each run the items of its own repo. Each run has a report. Agents can also attach
designs to a run or refresh reports on a dashboard.

It's a [Loco](https://loco.rs) app (Rust) with a SQLite database, up on hyperion at
`m8r.schmit.net`. [AGENTS.md](AGENTS.md) points coding agents at Loco's own skill, in
`.claude/skills/loco/`.

## How it fits together

```
 you, in a browser                      Duet, or any program
      │ a passkey, or a sign-in code         │ a token, or OAuth
      ▼                                      ▼
 nginx          m8r.schmit.net, TLS
      │
 ─────┼───────  m8r's container: what's below runs in it, as one account
      ▼
 m8r            m8r-cli start --scheduler: the pages, ────── SQLite, /data/m8r.sqlite
      │         the API and the MCP endpoint, and
      │         every minute, m8r-cli task tick
      ▼
 the command    $SHELL -lc 'claude -p …', in a clone, with the compiled prompt on stdin
      │         and a token of its own, for the API
      ▼
 its report     what it prints, which the run's page shows
```

m8r and its agents run in one container, as one account: it has your username there, and it's
nobody on the host.

- **Small.** m8r schedules agent runs, keeps your watchlist, and shows what the agents report.
  The agents do everything else.
- **Your environment.** A run is a command of yours, as a rule your agent CLI. It starts as the
  account, with the tools, logins and skills of the account's home. Your dotfiles repo says
  which tools those are, and how to install each, update it and sign it in. m8r has no list of
  its own: it installs and updates what the repo declares (see [Tools](#tools)).
- **A terminal in the browser.** The pages open a shell as the account, to look after its
  home. A sign-in, a clone and an update that you start each run in one.
- **Your prompts.** A task's prompt is yours. m8r's own part, the watchlist and what you ask
  of one run go where the prompt says, and the pages show exactly what an agent gets.
- **m8r knows where, and the prompt says what.** m8r knows the repos, which items are in
  which, and which run gets which, so an agent starts in one repo with that repo's items.
  What to do with them is the prompt's to say.
- **The forge is the source of truth.** About an issue or a PR/MR, m8r stores only its link and
  what you say about it: your priority, your note, and the next action. The
  link says which repo it's in, and whether it's an issue or a PR/MR. m8r asks the forge for
  the rest.
- **Access.** A person signs in with a passkey. A device that has none yet gets in one time
  with a sign-in code, to add its passkey. A program uses a token, or signs in with OAuth and
  gets the connection that you approve. A share link shows one run and its attached artifacts
  to a guest.
- **Errors clear themselves.** What's wrong is in one list, on every page. Nobody dismisses an
  error: what raises one clears it too, when its cause is gone.
- **Idle until it has a task.** m8r installs up, like any other service. It starts no run
  until you add a task.

## Deploying

m8r runs in one container, with the agents that it starts: podman runs it, as a systemd unit.
On hyperion, [install](../install) does m8r's part, as root (`sudo ./install`). It:

- builds the image, `localhost/m8r`, from the [Containerfile](Containerfile): m8r, which the
  build compiles, on a Debian with what a developer's tools expect. The host needs no Rust;
- writes the settings, `/etc/default/m8r`, once: your username is the account's name there;
- makes the directories that the container keeps, `/var/lib/m8r/data` and `/var/lib/m8r/home`;
- starts the container, `m8r.service`, and a copy of the database each day,
  `m8r-backup.timer`.

As it starts, the container makes the account that m8r and its agents run as, with your
username and a home, makes m8r's secret, and migrates the database. m8r is then up, with
nothing to do: it starts no run until it has a task. Your part, in this order:

1. Add `m8r.schmit.net` to public DNS.
2. Load the new site, and the firewall's rules for the container's bridge. The container
   starts only while the firewall is up. With these rules it reaches the internet and the
   LAN, and only the router reaches it:

   ```sh
   sudo nft -c -f /etc/nftables.conf && sudo systemctl reload-or-restart nftables
   sudo nginx -t && sudo systemctl reload nginx
   ```

3. Get a sign-in code, open m8r in a browser, and type the code on the sign-in page. The
   code works one time, for 10 minutes.

   ```sh
   m8r code
   ```

   m8r then shows **Passkeys**, a tab under **Settings**. Name this device and select **Add
   passkey**, and follow the browser prompt. The passkey signs the device in from then on:
   the code is spent, and its session ends after 8 hours.

4. Set up the account, in the pages. Each step is under **Settings**, but the last:

   1. **The username.** The Settings page shows the account's name. It's `M8R_USERNAME` of
      `/etc/default/m8r`, until you save another on that page. The save restarts m8r at
      once, which takes some seconds. The file keeps the name that it has: from then on,
      the settings say the name.
   2. **The SSH key.** Copy the SSH public key from the Settings page, and add it to your
      account on each forge that m8r clones from or pushes to.
   3. **The tools.** m8r installs its own by itself at the scheduler's first tick: `claude`,
      `codex`, `gh` and `glab` (see [Tools](#tools)). If you keep dotfiles, give their
      repo's address on the Settings page, as `git clone` takes it. Its root needs an
      `m8r.toml`, which says how to install the dotfiles, which more tools there are, and
      which tasks m8r keeps. The next update of the tools clones the repo, runs its install
      command, and installs each tool. **Update now**, on the **Tools** tab, does that at
      once, in a terminal.
   4. **The tools' sign-ins.** A tool that's signed out is an error at the top of each
      page. Its link goes to the tool's page: choose **Sign in** there, and follow the tool's
      own login in the terminal that opens, or paste an access token where the tool takes
      one, as `glab` does.
   5. **The repos.** On the Repos page, give each repo its project's URL. m8r clones it at
      the next tick (see [Repos](#repos)).

   The account has no `sudo`, and only its home stays from one start of the container to the
   next. So a tool installs into the home. For a Debian package, name it in `M8R_PACKAGES`
   in `/etc/default/m8r`, and run `sudo ./install`: the image then has it.

   For all else that the home needs, a [terminal](#terminals) in the pages is a shell of the
   account, and so is this, on the host:

   ```sh
   m8r shell
   ```

5. In the pages: add a task, and press "Run", then "Start". Until there's a task, every page
   says that it's missing.

The agent's command starts as `claude -p --dangerously-skip-permissions`: nobody is there to
approve a tool call. Each task has a command of its own. To start every new task with another
one, set `M8R_AGENT` in `/etc/default/m8r`, and run `m8r restart`.

`M8R_MANAGED` says whether the account that m8r runs as is m8r's own to manage. m8r's image
sets it to `true`: the account there is for m8r alone. m8r then sees to the account's name and
its SSH key, writes the files `username`, `fqdn` and `memory_limit_gb` in its data directory
for what starts m8r, and can restart itself. [Settings](#settings) says what it does. For
that it needs `ssh-keygen` and `id`, which the image has. It also clones the dotfiles repo
and your repos, and installs and updates the tools ([Tools](#tools)), for which it needs
`git`. Anywhere else it's `false` unless you set it. m8r then writes nothing outside its data
directory, reads no `~/.ssh`, and clones, installs and updates nothing.

## Using it

The menu has **Dashboards**, **Runs**, **Watchlist** and **Tasks**, and then **Advanced**,
which opens a list with what few need every day: **Settings**, **Repos**, **Terminals** and
**Errors**.

### Dashboards and artifacts

The home page opens the first dashboard you created. Pick a tab to see another, or bookmark
its address. **Manage dashboards** lets you create a dashboard or remove the selected one
and its artifacts. Creating one with an existing name opens it.

A run can leave an artifact on its own page, such as a design for an issue. For a
report you want to see every morning, ask the agent to publish to a named dashboard. For
example, use this prompt in a task with the pull/merge requests category and `review` action.

```
{{ m8r_prompt }}

Summarize these PRs and MRs in a static HTML table grouped by priority.
Publish it as "Open reviews" on the "Daily" dashboard. Include the repo in the
artifact name if the task runs in more than one repo.

{{ watchlist }}
```

The agent gets a [helper](bin/artifact) in `M8R_ARTIFACT`. A dashboard can have several
artifacts. The helper creates a missing dashboard by name. Reusing an artifact name within
one dashboard or run replaces the content in place. Different runs keep separate copies.
m8r keeps up to 64 dashboards and 32 artifacts per dashboard or run. At the limit you can
still refresh an existing artifact.

```sh
"$M8R_ARTIFACT" 'Design' design.html
"$M8R_ARTIFACT" 'Open reviews' report/ --dashboard 'Daily'
"$M8R_ARTIFACT" 'Prototype' 'https://example.org/shared/prototype'
```

- **Static HTML** can be one UTF-8 file or a directory with `index.html`. The helper bundles
  local `<img src>` images and `<link rel="stylesheet" href>` CSS from that directory and its
  subdirectories. Use PNG, JPEG, GIF, WebP, AVIF or SVG. Inline any assets referenced inside
  CSS, such as backgrounds and fonts, as data URLs. The upload limit is 8 MiB including the
  encoded assets and JSON. Only the bundled page goes into SQLite. Scripts, forms and network
  assets are blocked in the preview and in **Open full page**. The helper opens HTTPS links
  in new tabs. For direct API uploads use `target="_blank" rel="noopener noreferrer"` on links.
- **A hosted artifact** takes an HTTPS link that you can open, such as a shared Claude or
  ChatGPT artifact. Select **Preview** to load it in a sandboxed frame. If the provider blocks
  embedding or needs a login, use **Open original**. Access on the provider's site depends
  on its own sharing settings.
- **Share** copies a read-only link to the run and all its attached artifacts. If you share a
  run in progress, the page also shows artifacts the agent adds before it finishes. Reports
  published to a dashboard stay on that dashboard.

### Repos

A repo is a clone, and the project on its forge. m8r works in the repos that it has: a task
runs in some of them, and a watchlist item is in one.

- **The path** is where the clone is, from the repos dir of the [settings](#settings): with
  `~/git` there, `group/project` is the clone in `~/git/group/project`. A path that starts with
  `/` or `~` says its whole place, for a clone that's elsewhere: `/srv/project`, or
  `~/elsewhere/project`. With the project's URL and no path, the path is the project's own:
  `group/project`.
- **m8r clones a repo itself,** where it manages its account (see [Deploying](#deploying)). So
  the clone needn't be there when you add the repo: give the project's URL, and the path if the
  clone goes elsewhere. The next tick makes the clone, before it starts a run, and a run that
  waits for the repo starts in it at that tick. m8r clones over SSH, from
  `git@<host>:<group>/<project>.git`, with the account's key, so that key must be on the forge
  (see [Deploying](#deploying)). Nobody is there to answer, so git asks nothing: ssh takes the
  key of a host that it meets for the first time, and refuses a host whose key changed. A clone
  gets 30 minutes. Until the clone is there, the repo's row says "Not cloned yet", and that's
  no error. A clone that fails is the repo's error (see [Errors](#errors)): it says why, with
  the end of what git said. m8r tries that clone again 10 minutes later, and at once when you
  change the repo's path or URL. A repo with no URL has nothing to clone from, so m8r adds it
  only for a directory that's there. It does the same for a token whose scope isn't `all`: only
  who opens a terminal has m8r bring a project's files to the account (see [Access](#access)).
  Where m8r doesn't manage its account, it clones nothing: it adds a repo only for a directory
  that's there.
- **Clone** clones by hand, in a terminal: from an address that isn't the project's own over
  SSH, or when git has something to ask. Give the path that the clone gets, and in the URL
  field the address to clone from, as `git clone` takes it:
  `git@git.example.com:group/project.git`. A `~/` at its start is the account's home. m8r opens
  a [terminal](#terminals) that runs `git clone` with the two. You see what git says, and you
  answer what it asks. git clones to a directory beside the path's, with `.cloning` after its
  name, and the clone moves to the path when it's whole. So a directory at a repo's path is
  never half a clone, and no run starts in one. When git says that the clone went well, m8r
  adds the repo, with the project's URL as below: what you typed, if that's the project's
  address on its forge, and else what the clone's `origin` says. An address with no `scheme://`
  and no `host:` is a path of the machine to git, and names no project. A clone that failed
  adds nothing. What it left behind is the `.cloning` directory: while that's there, no other
  **Clone** starts to the path, and m8r says what to remove. One clone at a time writes to a
  place. So m8r clones nothing by itself while a terminal has a **Clone** in progress, and it
  refuses a **Clone** while it clones by itself. Before its own clone, m8r removes the
  `.cloning` directory that it finds: no terminal clones then, so a clone that was cut off left
  it. A repo of the list whose directory is missing has a **Clone** of its own: it clones to
  the path and from the URL that its row says now, and saves the row with them. If someone
  changes or removes that repo while git clones, m8r saves nothing: add the repo by its path.
  Before git runs, m8r refuses what it couldn't save after: a path that has a directory or a
  repo already, a project that has a repo, and the checkout of the dotfiles repo (see
  [Tools](#tools)). No repo's directory has a name that ends with `.cloning`. m8r clones only
  where it manages its account (see [Deploying](#deploying)). Anywhere else, clone the repo
  yourself, as the account.
- **The URL** is the project's, on GitHub or GitLab: `https://git.example.com/group/project`.
  Leave it blank, and m8r reads it from the clone's `origin`. Write it yourself when the
  clone's origin isn't the project that you follow, as with a fork.
- **A repo with no URL** takes no watchlist items. A task can still run in it.
- **A repo that's in use stays:** take its items off the watchlist and its tasks off it
  before you remove it. Its runs stay in the history.

### Tasks

A task is a unit of work: a command, the repos that it runs in, and its prompt. It runs at
its times, or when asked: "Run" queues its runs at once.

- **The name** says what the task is for, in your words: `nightly review`. It names the
  task's runs.
- **The repos** are the ones that the command starts in. Each time the task runs, a run
  starts in each of them, side by side.
- **The category** says which watchlist items a run gets: `all` the items of the run's repo,
  its `issues`, its `pull/merge requests`, or `none` (blank). A run never gets another repo's
  items.
- **Action** narrows the category to `triage` (issues), `review` (PRs/MRs), `work` (either)
  or done (blank). The default `all` includes every action. For a report that reads the
  forge directly, set Category to `none`.
- **Max items** limits those items. Items with an action come first, followed by the rest.
  Each group goes from urgent to high to medium. A limit of 0 includes all items.
- **Schedule** is the task's times, in words: `every weekday at 06:00`, `every 12 hours`,
  `every monday, thursday at 9:00, 15:00`
  ([hron](https://github.com/simpllyf/hron#expression-syntax) has more). A five-field cron
  expression works too, and m8r puts it in words. Times are on the server's clock, unless you
  add a time zone: `in America/New_York`. One expression can name several times, as the third
  one does. For times that don't fit one expression, write several, one to a line: the
  task runs at each one's times. The list shows each time as cron when possible.
  Hover over a cron expression to see it in words. The next run appears below the times.
  Leave it blank for a task that runs only when asked: the list then says "only when asked".
- **A task with no schedule** is for one-off work. Keep one or more, such as `ad hoc` or
  `investigate`, each with its own command, repos and standing prompt, and say what to do
  each time that you run one. The list has the tasks with no schedule first.
- **"Run"** is on the list and on a task's page. It asks before it queues anything: for a
  prompt of the run's own, and for the repos to run in when the task has several (all of
  them, at first). The prompt says what to do this time (see [Prompts](#prompts)). It can
  stay blank. "Start" queues a run in each of those repos, and your browser goes to the
  run's page, or to a list of those runs when there are several. That page says that m8r
  accepted them (see [Runs](#runs)).
- **Enabled** says whether the task runs at its times. Turn it off to stop a task for
  a while: it then starts nothing by itself, and its runs that wait are dropped, whoever
  asked for them. A run in progress goes on, and "Run" still works.
- **The command** is the exact line that a run starts, through the login shell of the account
  that m8r runs as: the model, the effort and the permissions go there. It starts as the
  agent's command. Any command that reads a prompt on stdin fits, so codex or gemini can take
  claude's place, and so does one that needs no prompt, such as `make release-notes`.
- **The prompt** is a template for what the command gets on stdin, which is the run's input
  (see below). It can be blank, for a command that says what to do itself.
- **A task that's removed** takes its runs that wait with it. Its other runs stay in the
  history.
- **A builtin task** is one that m8r keeps by its name, and not by its ID. So it comes back
  the same on a new machine. You can't rename it or remove it. Of a builtin task, the pages
  and the API change only the schedule and whether it's enabled. The list marks each one.
  There are two kinds:
  - **`update tools`** is m8r's own. Its run updates the dotfiles and the tools (see
    [Tools](#tools)), so its schedule says when that happens: `every day at 04:00`, until you
    say another. It has no repos, no command and no prompt. The scheduler's first tick makes
    it. A run of it that was due while m8r was down, or while runs were in progress, starts
    as soon as it can, and "Run" asks for one now.
  - **A task that your dotfiles repo's `m8r.toml` declares** (see [Tools](#tools)). The file
    says its name and all the rest. Where the file gives no `schedule` or no `enabled`, that
    one is yours to change in the pages, and where it gives one, the file wins and the form
    shows that field closed. m8r reads the file again at each update of the tools, and each
    time it looks at the tools. A task that the file no longer declares stays, as an
    ordinary task that you can change and remove. So commit your tasks to your dotfiles, and
    a new m8r has them after its first update.

### Prompts

A task's prompt is a [Tera](https://keats.github.io/tera/) template, which m8r compiles
when the run starts. It can use these, and the task's page lists them:

- Start agent prompts with `{{ m8r_prompt }}`, then describe the task. m8r tells the agent
  it runs unattended and explains reports and artifacts. If you select a watchlist category,
  it includes the watchlist commands even when there are no matching items.
- `{{ watchlist }}`: the watchlist items that the run gets, one to a line, such as
  `- item 12 (high, review): https://… Ship by Friday`. They're the items of the run's
  repo that match both filters, in the order above, up to the item limit. An
  item's number is what the API's commands take. With no items, it's `(nothing)`.
- `{{ run_prompt }}`: the run's own prompt, which is what "Run" asked for. It's blank when a
  time started the run, and when nobody typed one. Name it to say where it goes, or to tell
  the two kinds of run apart: `{% if run_prompt %}Do only this: {{ run_prompt }}{% else %}Triage
  the new issues.{% endif %}`. m8r puts it in as text: it's no template. If the task's prompt
  doesn't write the run's prompt whole, as it is, m8r adds it at the end, after a blank line.
  So what you ask of a run always gets to its command, and no task needs a change to take
  it. That's the case when the task's prompt doesn't name it, names it in a part that doesn't
  apply this time, or only tests it (`{% if run_prompt %}`). It's also the case when the
  task's prompt changes it with a filter, or writes it after a test of the whole of it or of
  its end (`run_prompt == "…"`): the command then gets it both ways.
- `{{ action }}` gives the task's action filter. A blank value selects done items.
- `{{ repo }}` and `{{ repo_url }}`: the run's repo, as its path (see [Repos](#repos)) and as
  the URL of its project. The URL is blank if m8r doesn't know it.
- `{{ category }}`: the task's category: `all`, `issues` or `pull/merge requests`. Blank
  with none.
- `{{ max_items }}`: the task's max items. It's 0 when a run gets all of them, so a prompt
  can say `{% if max_items %}Do no more than {{ max_items }} of them.{% endif %}`.
- `{% for item in watchlist_items %}` loops over the same filtered list so you can
  format each line yourself. Each item has `id`, `url`, `category`,
  `priority`, `note` and `action`.

A new task's prompt starts as this, and then you say what to do:

```
{{ m8r_prompt }}

The watchlist now:
{{ watchlist }}

```

A task's page shows its prompt compiled as a run in the first of its repos would get it,
with the watchlist as it is now. `{{ run_prompt }}` stands there for a run's own prompt, so
the text shows where one goes. A run's page shows the run's own prompt, and its input: the
compiled text that its command got. m8r refuses to save a prompt that doesn't compile, with a
run's prompt or with none, and shows Tera's error.

### The watchlist

The watchlist tracks issues and PRs/MRs by URL. Pick **All**, **Issues** or **PRs/MRs**,
then combine the repo, priority and action filters with a search for text in a title, URL,
label or note. The address keeps your filters. The page, API and MCP list urgent items
first, then high and medium. Within each priority, items with an action come first. The
rest of the order is by repo, then issues before PRs/MRs, then by number.

- **The URL says where and what.** An item is in the repo whose project its URL names, and
  it's an issue or a pull/merge request. You say neither. m8r takes an item only for a repo
  that it has: add the repo first.
- **Priority.** Medium means you care about it, high means it matters more, and urgent means
  it can't wait. An item is medium until someone says more.
- **Action** tells an automation what to do next. Use `triage` to assess an issue, `review`
  to review a PR/MR, or `work` to make changes for either. **Done** is the empty string
  (`""`), the default. Clear the action when it is complete. At midnight on the
  server's clock, m8r removes done items from the watchlist. The issues and PRs/MRs stay
  on the forge. Setting an action starts no run.
- **The note** says why you follow the item. The table shows the full text. You can enter
  a note when adding an item and edit it later through the API or MCP. m8r joins lines
  so each item takes one line in a prompt.
- **m8r asks the forge** for each item's title and state every ten minutes: `gh` answers for
  github.com, and `glab` for any other host. An item whose issue or PR/MR closed or merged
  leaves the list by itself.
- **Everyone keeps it.** You do in the pages. An agent does while it runs, as `m8r_prompt`
  tells it to: an agent that sees a merged MR takes it off the list. Duet does through the MCP
  endpoint.

### Runs

The scheduler runs the **tick** every minute in its own process.

1. The tick clears the scheduler's error, removes done watchlist items at local midnight,
   checks setup and looks at the repos (see [Errors](#errors)).
2. It queues a run per repo for each task due in this minute. These runs have no prompt of
   their own. It skips repos where such a run of that task is already waiting.
3. It asks the forges about the watchlist, checks whether a run can reach m8r's API, and
   looks at the dotfiles repo and asks the tools how they are (see [Tools](#tools)).
4. It takes the run lock. If another tick holds it, runs are in progress and this tick stops.
5. It marks any runs still listed as running as failed because the previous tick died.
6. It updates the tools, if their time has come.
7. It starts the oldest queued run and the other queued runs of its task, one in each repo,
   then waits for them to end.

Before it starts the runs, the tick clones the repos that have no clone, where m8r manages
its account (see [Repos](#repos)).

A run:

1. takes its task and its repo as they are now, and compiles the task's prompt with that
   repo's items and the run's own prompt. That text is the run's input. It fails here if its
   repo is gone or is no longer one of the task's, if its clone isn't there, or if the prompt
   doesn't compile;
2. starts the command through the login shell, in its clone, with the input on stdin. The
   login shell gives it the `PATH` and environment that you get in `m8r shell`. It
   gets nothing of m8r's own environment: not its secret, and not a setting such as
   `DATABASE_URL`, which a tool in a repo would take for its own;
3. ends when the command does. m8r kills a run that passes two hours, and whatever the run
   started goes with it;
4. keeps what the command printed. It's `done` if the command exited with 0, and `failed`
   if not. `done` says that the command ended well, and not that its work is good.

- **One task at a time,** in the order they were queued. A task's runs go together,
  one in each of its repos, so a task with ten repos starts ten agents at once. Two
  runs never work in the same clone at the same time. Like cron, a minute that passes
  while the scheduler is off is skipped.
- **A run can have a prompt of its own:** what "Run" asked for (see [Tasks](#tasks)). A run
  that a time started has none. A run with a prompt waits its turn, and no other run stands in
  for it. It starts unless you drop it first: with "Remove" on its page, or when you disable or
  remove its task, or take its repo from the task. Several of them for one task and repo start
  in the order asked, one for each tick. Only the same prompt, asked again for the same task
  and repo while the first run still waits, gives that run back: a form that a phone sent twice
  makes one run. m8r keeps a prompt as you typed it, without the blank lines before it and the
  space after it.
- **m8r says that it has your run.** The page of a run that waits says that m8r accepted it,
  and that it starts within a minute, or after the runs that are ahead of it. You can close
  the browser. The same address shows the run later: what it prints as it comes, its report
  and its artifacts. When one "Run" made several runs, a list of them says the same, at an
  address of its own: `/runs?id=12,13`.
- **A run that waits can be taken back.** "Remove" on its page drops it, and it never starts:
  a prompt with a mistake in it doesn't have to run. A token needs `tasks` beside `runs` for
  that. A run that has started stays, and its page says so.
- **The API is at hand.** The command gets `M8R_URL`, the address on this host, and
  `M8R_TOKEN`, a token that lasts for the run. It can update watchlist items and publish
  artifacts for this run or a dashboard. `M8R_ARTIFACT` points to the publishing helper.
- **What a run prints is its report.** Include links to public work such as a PR/MR in the
  report. Attach designs or diagrams as artifacts. m8r collects no other files.
- **A stream is read.** With `--output-format stream-json --verbose` in a task's command,
  `claude -p` prints a stream: a line of JSON for each thing that the agent says and does, as
  it does it, and at the end its answer. m8r knows that stream by its first line. The run's
  report is then the answer, as `claude -p` prints it alone, and not the lines of JSON. A run
  that ends with no answer, such as one that m8r killed, leaves the steps that it got to. Any
  other output is text: m8r reads no other tool's stream. With `--include-partial-messages`
  too, the stream has what the agent says a few words at a time, as it writes them, and the
  run's page shows the agent writing:

  ```
  claude -p --dangerously-skip-permissions --output-format stream-json --verbose
  --include-partial-messages
  ```
- **The list says when, and for how long:** `2026-11-23 06:00 – 06:14 (14 min)`, with the day
  once unless the run ended on another day. It says when a run was created only if the run
  then waited two minutes or more: a tick starts a run within a minute, so that one waited
  for other runs. Under a run's name is the first line of its own prompt, so the runs of one
  task can be told apart.
- **The history keeps what ran:** a run's page shows its task's name, its command, its own
  prompt if it has one, its input, and what the command printed. That last shows as markdown
  of GitHub's kind (tables, task lists, footnotes, notes such as `> [!WARNING]`, and a bare
  web address as a link), and a tab away as it was printed, to copy. A link in it opens in a
  new window, so the run's page stays open. A part of it can fold, as on GitHub: `<details>` with a
  `<summary>`, each at the start of a line. Its first line shows, and a click opens the
  rest. `<details open>` starts open. To look closer, get a shell (`m8r shell`), go to the
  clone, and resume the agent's session: `claude --resume <id>`. Claude Code leaves a `-p`
  session out of the list that `claude --resume` shows, so take the id from the name of the
  session's file in `~/.claude/projects/`.
- **A run in progress can be watched.** What its command prints goes to a file as it comes,
  and into the run's row when the run ends. While the run is in progress, m8r sends its page
  what's new in the file some ten times a second, over one connection that stays open
  (`GET /api/runs/<id>/output`, server-sent events). The page has two tabs for it, and m8r
  sends each on its own. "Raw" is the text as it was written: of a stream, what the agent
  says, and a line for each tool that it uses. "Markdown" is the same as the agent's steps,
  which m8r renders: what it said, and each tool that it used, in one line. Not what a tool
  gave it, and not the steps of the agents that it started. The page adds to what it shows
  and never loads again, so it stays where you scrolled to. A part that folds is open while
  the agent writes its step. When the run ends, its report takes the steps' place and the
  page refreshes the attachments. A share link shows the same. In a terminal, `m8r task runs` lists
  the runs that aren't over, and `m8r task output id:12` prints what run 12 has printed, as
  it was printed, and goes on until the run ends. The page and the terminal show only what
  the command prints: `claude -p` prints its answer, when it's done, unless its command
  asks for a stream.
- **A run can be shared.** Choose **Share** to copy a link to the run and its artifacts.
  Anyone with the link can read them for 72 hours (see [Access](#access)).

### Terminals

A terminal is a shell in a page: the login shell of the account that m8r runs as, in that
account's home, with the tools and the logins that a run gets. Use it to set that home up and
to look after it: install a tool, log it in, clone a repo, or see what an agent left behind.

- **New terminal** opens one and shows its page. The terminal is as big as the page has room
  for, on a phone too. On a touch screen, a row of keys under it has what a phone's keyboard
  lacks: Esc, Tab, Ctrl and the arrows. Ctrl counts for the next character that you type.
- **A terminal goes on when you leave its page.** m8r keeps the last mebibyte of what it
  printed, and a page that comes back shows that first: after you looked elsewhere, or after
  the connection dropped. A program that draws the whole screen, such as an editor, can look
  wrong on a page that came back, until it draws again. What you type while the page has no
  connection goes to the terminal when the page has one again. A page that nobody looks at
  draws slowly. If the terminal prints much meanwhile, the page starts anew with what m8r
  keeps.
- **Two pages can show one terminal,** which then has the size of the page that last said its
  own. You can type on each. A program can ask its terminal a question, such as where the
  cursor is, and each page's terminal answers by itself. m8r takes the first answer to a
  question and drops the others, so the program gets one answer. A page that comes back
  gets the questions again with what the terminal printed, and m8r drops its answers to
  those that have one.
- **It ends when its shell does,** as after `exit`. It then stays in the list, with what it
  printed and its exit status, until you close it or a new terminal needs its place.
- **Close** ends a terminal as closing a terminal window does. Its processes get a hangup, and
  a second later m8r kills what's left of the shell's process group. What cut itself loose
  from its terminal goes on, such as a `tmux` server or a command under `nohup`.
- **A button can open a terminal for one command.** **Update now** and a tool's buttons on
  the [Tools](#tools) page do, and so does **Clone** on the Repos page. The terminal runs
  that command and ends with it. Its name is the button's, with the tool or the repo that
  it's for, such as "claude: Sign in", and the list shows the command beside it. It's one of
  the 8.
- **m8r keeps 8 terminals,** and the page says so when they're all open.
- **The terminals belong to m8r's pages.** No table holds them, so they end when the pages
  stop, each as "Close" ends it: `m8r restart` on the host ends them all, as an update does,
  and so does **Restart m8r** in [Settings](#settings). A terminal's ID is eight letters and digits
  that m8r picks at random. So a page that's left from before a restart finds no terminal,
  and says that its terminal is gone. An address with no terminal shows the list of the
  terminals, with one line: "That terminal is gone, and m8r keeps nothing of it: someone
  closed it, a new terminal took its place, or m8r started again."
- **A terminal's environment is a run's:** what the login shell makes of who the user is, and
  nothing of m8r's own settings (see [Runs](#runs)). `TERM` is `xterm-256color`.
- **Only a session opens a terminal,** or a token of scope `all` (see [Access](#access) and
  [Security](#security)).

### Settings

The settings are one record, which says who m8r is on its host. The Settings page shows and
changes it, and so does the API. **Tools**, **Passkeys** and **Connections** are tabs of the
page (see [Tools](#tools) and [Access](#access)).

- **Username** is the name of the account that m8r runs as: a Unix account name.
- **Dotfiles repo** is the account's dotfiles, as `git clone` takes them:
  `git@git.example.com:you/dotfiles.git`. A path of the machine is from the account's home,
  and a `~/` at its start is that home. Where m8r manages its account, it clones them into
  the repos dir, and installs and updates what their `m8r.toml` declares (see
  [Tools](#tools)). Anywhere else it clones nothing: it reads the file from a checkout that's
  there, and shows the tools. With no dotfiles repo, m8r looks after its own tools alone.
- **Repos dir** is where the clones are: `~/git`, until you say another place. It starts with
  `~/` or `/`. A repo's path is from it (see [Repos](#repos)). A change moves no clone. Move
  the clones too: a repo whose directory is then missing gets a new clone at the next tick,
  where m8r clones repos itself. Anywhere else it has its error, and its runs fail.
  m8r refuses a repos dir that makes two repos one clone. Where m8r manages its account, the
  `m8r.toml` of the dotfiles repo can say the repos dir, and the file wins: the page then
  shows the field closed, and m8r refuses another value.
- **FQDN** is the name that people and MCP clients reach m8r at: a host name and nothing more,
  such as `m8r.example.com`, with no scheme, no port and no path. m8r keeps it lowercase. With
  no FQDN, m8r's address is the one that its environment says (`HOST`). Passkeys and
  connections belong to a name. So after a change, sign in with a sign-in code from
  `m8r code`, and add a passkey again. The proxy in front of m8r and its certificate must
  answer for the name: m8r changes neither.
- **Memory limit GB** is the most memory that m8r and its runs get: a whole number of GB from 1
  to 99999, where 1 GB is 1024³ bytes. With no value, the limit is 62.5% of the system's
  memory. Where m8r can read the limit that's in force (`/sys/fs/cgroup/memory.max`), the page
  shows it, with "set" for a limit of whole GB and "automatic" for any other.
- **The SSH public key** is the one that m8r's account shows to a forge. Copy it from the
  page, and add it to your account on each forge that m8r clones from or pushes to. Where
  m8r doesn't manage its account, it makes no key and leaves the account's key files alone:
  the page then shows a key only if the record has one, from a start that did manage it.

Where `M8R_MANAGED` is `false`, m8r only keeps what you say: nothing there reads the username,
the FQDN or the memory limit GB, and the page says so. Where it's `true`, m8r manages its
account, and each start of the pages sees to it:

- **The name.** A blank username takes the name that the account has. m8r refuses a name that
  another account has. What starts m8r gives the account a new name, and moves its home. Until
  a start does that, the page says which name is in use, and which one comes.
- **The address.** A record with no FQDN takes the name that people reach m8r at, if `HOST` is
  `https://` and a host name with a dot, and nothing more: `https://m8r.example.com` gives
  `m8r.example.com`. It takes none from `http`, from `localhost`, from an address in numbers,
  or from an address with a port or a path. So the name that was only in the environment is in
  the record, and from then on the record rules: m8r's address is `https://` and the FQDN.
  While the address in use is another one, the page shows it.
- **The files.** m8r writes `username`, `fqdn` and `memory_limit_gb` in its data directory, for
  what starts m8r: in the container, the entrypoint reads the first two at its start, and the
  host reads the third before it starts the container. Each file is one line, which is the
  record's value, and a field with no value has no file. A save writes the files of what it
  changes before the record keeps the change, and a save that fails leaves them as they were.
  Each start makes the three say what the record says.
- **A change that needs a restart.** A start applies the username, the FQDN and the memory
  limit GB. So a save that changes one of them restarts m8r at once, from the page and from the
  API. While something is in progress that a restart would end, m8r keeps the change and
  stays up: the page says that the change waits for a restart, and **Restart m8r** applies it
  when nothing is in progress.
- **Restart m8r** ends the pages cleanly, with exit status 0. What keeps m8r up must start
  it again after such an end, and not only after a failure. m8r refuses while a restart would
  end something: a run, an update of the tools, or a tool's **Install** or **Update** in a
  terminal (see [Tools](#tools)). From the request until the process is gone, no tick starts
  a run. A request in progress gets its answer, and a connection that stays open is cut after
  five seconds. The pages get the same five seconds when the system tells them to stop, and
  from then on no tick starts a run either.
- **The key pair.** A record with no key pair takes the key in `~/.ssh/id_ed25519`, if the
  home has one: the forges may know that key. Its public key is the one that `ssh-keygen`
  reads from it, whatever the `.pub` beside it holds, so m8r takes no key that has a
  passphrase. With no key in the home, m8r makes an Ed25519 pair with `ssh-keygen`, with no
  passphrase and with a comment that names m8r and its host. Then, at every start, m8r
  writes the record's pair in `~/.ssh` where the files differ (the directory with mode 700,
  the keys with 600 and 644). So the record is the identity: a new home gets the same key
  back.
- **What m8r can't do** for the account is the error `account`, until a start that goes well.

### Tools

The tools are what a run finds in the account's home: your agent CLIs, `gh`, `glab`, and all
else that your dotfiles install. m8r installs them, keeps them up to date, and shows which
of them need a sign-in. **Tools** is a tab under Settings.

m8r brings four tools of its own: `claude`, `codex`, `gh` and `glab`. So a new m8r with no
dotfiles repo installs those at its first update, and each one's page signs it in (see
"A tool's page" below). They're in `src/builtin.toml`, in the format of the file below.
m8r installs and updates them only where it manages its account (`M8R_MANAGED`, as in its
image). Anywhere else, as on your own machine, it only asks each one how it is.

Your dotfiles repo says which more there are, in a file at its root, `m8r.toml`. The repo is
the dotfiles repo of the [settings](#settings). A tool of the file that has the name of one
of m8r's own takes from it each key that the file leaves out: the file below installs `gh`
with mise, and still gets m8r's `token` command. The file also says which tasks m8r keeps
(see [Tasks](#tasks)). This is the file of the dotfiles that m8r is built for:

```toml
# What m8r does with these dotfiles, where it manages its account: see "Tools" in m8r's README.
# Each command runs in a login shell of its own, so `.commonenv` gives it the PATH.

# Where the repos are. It wins over m8r's own setting.
repos_dir = "~/git"

# Runs in this checkout after each pull.
install = "./install"

# A tool: `install` runs when `version` fails, and `update` when it succeeds. `login` runs in
# a terminal, and `status` succeeds when the tool is signed in.

# Its help names no version flag, so this asks only whether it's there.
[[tools]]
name = "agy"
install = "install_tool antigravity"
update = "agy update"
version = "command -v agy"
login = "agy login --no-browser"
status = "agy login --status"

[[tools]]
name = "claude"
install = "install_tool claude"
update = "claude update"
version = "claude --version"
login = "claude auth login"
status = "claude auth status --text"

[[tools]]
name = "codex"
install = "install_tool codex"
update = "codex update"
version = "codex --version"
login = "codex login --device-auth"
status = "codex login status"

# Its installer installs the newest again, so it has no `update`.
[[tools]]
name = "herdr"
install = "install_tool herdr"

# Before mise: `mise install` needs uvx for its pipx tools.
[[tools]]
name = "uv"
install = "install_tool uv"
update = "uv self update"
version = "uv --version"

[[tools]]
name = "mise"
install = "install_tool mise"
update = "mise self-update --yes"
version = "mise --version"

[[tools]]
name = "opencode"
install = "install_tool opencode"
update = "opencode upgrade"
version = "opencode --version"
login = "opencode auth login"

[[tools]]
name = "rustup"
install = "install_tool rustup"
update = "rustup update"
version = "rustup --version"

# mise has these two, from `.config/mise/config.toml`.
[[tools]]
name = "gh"
install = "mise install gh"
update = "mise upgrade gh"
version = "gh --version"
login = "gh auth login"
status = "gh auth status"

[[tools]]
name = "glab"
install = "mise install glab"
update = "mise upgrade glab"
version = "glab --version"
login = "glab auth login"
status = "glab auth status --all"

# A task that m8r keeps by its name. This one is m8r's own, whose run is the update of the
# tools: the file says only when it runs.
[[tasks]]
name = "update tools"
schedule = "every day at 04:00"

# A task of yours. With no `enabled` here, you turn it on and off in the pages.
[[tasks]]
name = "nightly review"
category = "pull/merge requests"
action = "review"
max_items = 5
repos = ["gregschmit/hyperion"]
schedule = ["every weekday at 06:00", "every saturday at 10:00"]
command = "claude -p --permission-mode acceptEdits"
prompt = """
Review each of these, and post what you find.
"""
```

Every key is optional, but the `name` of a tool and of a task.

| Key | What it says |
| :-- | :-- |
| `repos_dir` | Where the repos are: a place that starts with `~/` or `/`. It wins over the repos dir of the settings. |
| `install` | The command that installs the dotfiles. It runs in the checkout, after each pull. |
| `[[tools]]` | A tool. The update takes the tools in the file's order. |
| `name` | The tool's name: letters, digits, `-`, `_` and `.`, 64 characters at most. A name is one tool. |
| `install` | The command that installs the tool. An update runs it when `version` fails. |
| `update` | The command that updates the tool. Without it, an update runs `install` again. |
| `version` | The command that prints the tool's version. When it fails, the tool isn't installed. Without it, or when it gives no answer in 15 seconds, m8r takes it that the tool is installed. |
| `login` | The command that signs the tool in. It needs a person, so it runs only in a terminal. |
| `token` | A command that signs the tool in with an access token: it reads the token on its stdin, and finds the host's name in `M8R_HOST`. The tool's page has a form for it. |
| `status` | The command that succeeds when the tool is signed in. m8r keeps what it prints. When it gives no answer in 15 seconds, m8r can't tell, and says so. |
| `[[tasks]]` | A builtin task (see [Tasks](#tasks)). m8r's own, `update tools`, takes only `schedule` and `enabled`. |
| `name` | The task's name. A name is one task: a task of yours that has it becomes this one. |
| `category`, `action`, `max_items`, `command`, `prompt` | What the task's form takes for each. Left out: no items, every action, no limit, and blank. |
| `repos` | The paths of the task's repos, as the Repos page has them. Each must be one of m8r's repos. |
| `schedule` | The task's times: one, or a list. Left out, the schedule is yours to say in the pages. |
| `enabled` | Whether the task runs at its times. Left out, that's yours to say in the pages, and a new task starts enabled. |

A command is a line for the account's login shell, as a task's command is. Each one gets a
login shell of its own, because an install changes what the next command finds on `PATH`.
`install` starts in the checkout, and a tool's commands start in the home. A command gets
nothing of m8r's own environment (see [Runs](#runs)).

m8r refuses a file that it can't use, and says why: a key that it doesn't know, a tool or a
task with no name, two with one name, a `schedule` that names no time, or a `repos_dir` that
says no whole place. A task that the file declares well, and that m8r can't keep, is an
error of its own (`m8r.toml tasks`), and the other tasks are kept: a repo that m8r doesn't
have, or a prompt that doesn't compile. A misspelled key would else do nothing, and nobody
would know. A
checkout with no `m8r.toml` is an error too, and the tools stay as they were: a file that
went away by mistake doesn't read as one that declares nothing. A file that's there and
empty declares nothing.

- **The checkout** is the repo's name in the repos dir: `~/git/dotfiles` for
  `git@git.example.com:you/dotfiles.git`. An update clones it when it's missing, as m8r
  clones a repo (see [Repos](#repos)): beside its place first, so the checkout is never half
  a clone. A repo that isn't cloned yet is nothing wrong, and one that m8r can't clone is an
  error. While it has no clone, m8r looks after its own tools alone. When a clone that was cut
  off left its `.cloning` directory
  there, the next update clones nothing, and its error says what to remove. From then on m8r
  only pulls, with `git pull --ff-only origin`: change your dotfiles on your own machine,
  and push.
  - **Its own changes are an error:** a pull that git refuses, a tracked file with a change
    that isn't committed, and a commit that the origin doesn't have. git pulls beside the
    last two and says nothing, so m8r asks git about them after each pull, and it's an
    error too when git can't say. m8r forces nothing, the changes stay, and the update goes
    on with the checkout as it is. A file that git doesn't know is no change.
  - **It must be the settings' repo.** m8r runs what the checkout's file says. So a directory
    at the checkout's place counts only when it's a clone whose `origin` is the dotfiles
    repo of the settings: by the same address, by another address of the same project on
    its forge, or, for a path of the machine, by the same directory. A `file://` address is
    the path in it. An `origin` with more than one address counts for none: git pulls from
    the first one, and m8r doesn't guess. From anything else m8r reads nothing and runs
    nothing, and the error says what's there. This matters when you change the dotfiles repo
    to one with the same name: move the old checkout away first. m8r pulls from `origin`
    and from nothing else: git refuses a branch that follows another remote, and that's an
    error.
  - **It's no repo of the Repos page.** m8r adds no repo at the checkout's place and clones
    none there, and the settings take no dotfiles repo and no repos dir that would put the
    checkout at a repo's clone. A run that worked in the checkout would change it under
    the update. To have a task work on your dotfiles, give it a clone of its own at another
    path. A repo whose clone is at the checkout's place has an error until you remove it or
    change its path.
- **The file's `repos_dir` wins.** When it says another place than the settings do, the
  update moves the checkout there before `install` runs, and the settings take the file's
  value. It moves no other clone, and [Settings](#settings) says what the page does with its
  field while the file says a `repos_dir`. When a directory is in the checkout's new place
  already, the update stops there, and its error says what to move. Two ways to write one
  directory are no move: the settings take the file's way.
- **An update** clones the dotfiles repo or pulls it, reads the file, keeps the tasks that
  it declares, runs `install`, and then takes each tool, the file's and m8r's own: one whose
  `version` fails gets its `install`, and any other gets its `update`, or its `install`
  again if it has none. Last, m8r asks each tool for its `version` and its `status`, and
  keeps what they say. A step that fails is an error, and the update goes on: a tool that
  can't be installed doesn't stop the others. Only these end an update before the tools:
  something else at the checkout's place, a file that it can't use, a checkout that can't
  move to the file's `repos_dir`, and settings that got another dotfiles repo or repos dir
  while git worked. With no dotfiles repo, or with one that m8r can't clone, an update is of
  m8r's own tools. So a new account has them before its key is at the forge.
- **Update now**, on the Tools page, runs an update in a [terminal](#terminals)
  (`m8r task update`). You see each step there, and you answer what a command asks. It
  waits while a run is in progress, and no run starts while it works. Of this update, the
  Tools page keeps the steps and what failed, and says so. What the commands printed was in
  the terminal.
- **By itself.** The update is the run of the builtin task `update tools` (see
  [Tasks](#tasks)). When a time of that task's schedule has come since the last update
  ended, the next tick queues its run and starts it, when no run is in progress. Runs that
  are due wait until it ends. Tools that were never updated are due at once, so a new m8r
  installs its tools at its first tick. The run's page shows what the update prints as it
  comes, and keeps it. A step that failed makes it a run that failed. "Run" on the task
  asks for an update at the next tick.
  Nobody is there: a command has no terminal and nothing to read, so one that asks a question
  fails, git asks for no password, and ssh takes the key of a host that it sees for the
  first time (it still refuses a host whose key changed). A command gets 20 minutes, and the
  whole update 60.
  A command that prints more than 16 MiB ends there, as one does at its time limit, and at
  any time a `version` or a `status` that prints more than 1 MiB is one that gave no answer.
  After that time m8r starts no command and asks no tool: a tool that it didn't get to has an
  error that says so, until the next update. The Tools page keeps what the update printed until
  the next one, and the log has a line for its start and one for its end, with how many
  steps failed. An update that m8r missed while it was down comes at the next tick. So does one
  that a stop of m8r ended: the stop ends the command in progress, m8r keeps nothing of what a
  tool said while it ended, and the tick starts no run.
- **A restart waits for an update,** as it waits for a run, and for a tool's **Install** or
  **Update** in a terminal too. On the host, `m8r status` and `m8r task runs` show what's in
  progress as a line with the ID 0, which no run has, and `m8r restart` waits for it.
  `m8r restart --now` doesn't wait: it ends what's in progress, and an update that it ended
  comes again at the first tick after the start. For **Restart m8r** in the pages, see
  [Settings](#settings).
- **The Tools page** shows the dotfiles repo, its checkout and the commit that it's at, what
  the file says, when the tools were last updated, and what the last update printed. **Tools
  updated at** is when the last update ended, whatever failed in it: the errors say what did.
  It's of one dotfiles repo: a save of another one in the settings clears it, so that repo's
  first update is due. The save ends what m8r said of the repo before, too: the errors of
  its checkout, of its file and of its `install`, and what a tool's `install` or `update`
  said. Each tool has its version, whether it's signed in, with what its `status` printed,
  and when m8r last asked. m8r asks each tool every 10 minutes. **Check now** asks them all
  at once.
- **A tool's page** (`/tools/<name>`) is where its error links to, and its name on the Tools
  page. It shows how the tool is, and what puts it right, in order: **Install** while it
  isn't installed, and then **Sign in**. Sign in opens a terminal that runs the tool's
  `login`, in the account that the agents run as. Most tools print an address to open in
  another tab of your browser, and a code to type there or to paste back. For a tool with a
  `token` command, the page also has a form: the host's name and an access token, which you
  make at the forge. `glab` signs in that way with a personal access token (scopes `api` and
  `write_repository`), and `gh` takes one too. The token goes to the tool on its stdin: m8r
  keeps none of it, and it's on no command line and in no log.
- **A tool's buttons** are the commands that it has: **Install**, **Update** and
  **Sign in**. Install and Update each open a terminal that runs that one command, at once:
  it doesn't wait for a run. When the command ends, m8r asks the tool again, and the page shows
  the answer.
  One thing at a time changes the tools: while an update is in progress, m8r opens no such
  terminal, and says so. An **Install** or an **Update** counts as one for as long as its
  terminal takes, so no update of the tools starts under it, and no second command. Close
  its terminal if it waits for nobody. A **Sign in** holds nothing back.
- **In a terminal, nothing has a time limit:** you're there. An update there holds the runs
  back for as long as it takes, and a tool's **Install** or **Update** holds the next
  updates back. One that's still in progress after 90 minutes is an error until it ends:
  it may wait for an answer that nobody gives. Answer it, or close its terminal.
- **What's wrong is an error** (see [Errors](#errors)): a dotfiles repo that m8r can't clone
  or pull, a checkout with changes of its own or with something else at its place, a file
  that it can't use, an `install` that failed, a tool that isn't installed, a tool that's
  signed out, and an update or a command that has been in progress for long.
- **Where m8r doesn't manage its account** (`M8R_MANAGED` is `false`), it clones, installs
  and updates nothing, and the page has no button for that. If the dotfiles repo is cloned
  at its place, the page shows what its file declares and how each tool is, and a tool that
  isn't installed or is signed out is an error there too.
- **With no dotfiles repo** in the settings, m8r reads no file and keeps no task of one. It
  still looks after its own tools.

In m8r's container, only the home stays from one start to the next (see
[On hyperion](#on-hyperion)), and the account has no `sudo`. So a tool must install into the
home. The tools of the file above do: each one's installer downloads a build there, and the
image has what the installers use (`bash`, `curl`, `git`, `tar`, `unzip`, `xz`, a C compiler
and Python). So by what their installers do, none of them needs a package in
`M8R_PACKAGES`. A tool that does need a Debian package says so when its `install` fails, in
its error. [Deploying](#deploying) says how the image gets a package.

### Errors

What's wrong is in one list. Every page shows the open errors at the top, one at a time, and
the Errors page lists them with the ones that were cleared in the last 30 days. An error's
subject is a link to where you put it right: a tool's error goes to that tool's page, with
its **Install** and its **Sign in**, and the error of a missing task goes to a new task's
form.

Nobody clears an error by hand. Whatever raises one clears it too:

- **`task <id> in <repo>`:** a run of the task failed in that repo. It clears when the
  task's next run there goes well, or when the task drops the repo or is removed. It
  links to the run that failed.
- **`repo <path>`:** the repo's clone isn't there and m8r can't make it, a clone that m8r made
  by itself failed, its `origin` names a project that another repo has, or its clone is the
  checkout of the dotfiles repo (see [Tools](#tools)). m8r can't make the clone of a repo with
  no URL, nor any clone where it doesn't manage its account (see [Repos](#repos)). A clone that
  failed says why, with the end of what git said, and m8r tries again 10 minutes later. A tick
  raises the error, and clears it when it's put right: for a clone that failed, when a later
  one goes well or the clone is there.
- **`tasks`:** there's no task of yours, so no agent runs. It clears when there's one. m8r's
  own task, `update tools`, doesn't count.
- **`scheduler`:** a page found no tick for a few minutes. The next tick clears it.
- **`API`:** a tick couldn't reach m8r's pages as a run would, so an agent can't change the
  watchlist. A tick that can clears it.
- **`account`:** where m8r manages its account, a start of the pages couldn't write a file for
  what starts m8r, or couldn't read or write its SSH key (see [Settings](#settings)). A start
  that can clears it.
- **`passkey <id>`:** m8r can't read the passkey's row, so that passkey signs nobody in. The
  other passkeys work. A passkey prompt that starts raises it, and it clears when you remove
  the passkey on the Passkeys page.
- **`gh`, `glab`:** the tool is missing, or it failed for a host, when m8r asked a forge about
  the watchlist. It clears when the tool works, or when no item needs it.
- **`dotfiles`:** the address of the dotfiles repo gives its checkout no name, or something
  else is at the checkout's place. Or, where m8r manages its account: an update of the tools
  couldn't clone it, pull it or move its checkout, or the checkout has changes of its own
  (see [Tools](#tools)). A repo that isn't cloned yet is no error: the next update clones
  it. A tick clears what it can see for
  itself, and an update clears the rest: after you put the checkout right, choose **Update
  now**. A save of another dotfiles repo in the settings ends this error, and those of
  `m8r.toml` and `install`.
- **`m8r.toml`:** m8r can't use the file of the dotfiles repo, and the error says why. A tick
  reads the file again each minute, and clears the error when the file is right. So does an
  update. While the error is open, the tools and the tasks are as they were. Push the fix:
  the next update of the tools pulls it, and **Update now** pulls it at once.
- **`m8r.toml tasks`:** the file declares a task that m8r can't keep, and the error says
  which and why: a repo that m8r doesn't have, a prompt that doesn't compile, or a name that
  two would have. The task stays as it was. Whatever reads the file clears the error when
  each task is right.
- **`install`:** the dotfiles' `install` command failed at the last update of the tools. An
  update where it goes well clears it.
- **`update`:** an update of the tools, or a tool's **Install** or **Update** in a terminal,
  has been in progress for more than 90 minutes. It clears when that ends.
- **`tool <name>`:** the tool isn't installed, it's signed out, or its `install` or `update`
  failed: at the last update, or when you ran it from the Tools page. What the tool says when
  m8r asks it next clears the first two (see [Tools](#tools)). The third clears when that
  tool's next `install` or `update` goes well, or when the settings get another dotfiles
  repo. A tool that leaves the file takes its error with it. A tool that gives no answer in
  time is no error: m8r can't tell how it is. The error links to the tool's page.

### Access

Each kind of caller has one way in:

| Caller | Way in | How long it lasts |
| :-- | :-- | :-- |
| Your device | a passkey, which starts a session | The passkey: until you remove it. Its session: 7 days after its last use, 30 days at most |
| A device with no passkey yet | a sign-in code, which starts a session to add its passkey in | The code: 10 minutes, one use. Its session: 8 hours |
| An agent in a run | the run's own token | Until the run is over |
| An MCP client, such as Claude | a connection, which you approve | Until you revoke it, or the client stays away for 90 days |
| Another program | a token that you make for it | Until you revoke it |
| A guest | a share link, for one run | 72 hours |

Anyone else gets the sign-in page, the three requests that sign someone in, m8r's own icons,
logo and web manifest, and what an OAuth client needs before it has a token (see
[Security](#security)).

- **A passkey** signs your device in. In **Settings**, under **Passkeys**, name a device or
  password manager and click **Add passkey**. Next time, choose **Sign in with a passkey** and
  follow the device prompt. You return to the page you asked for. Use a recent browser at the
  configured HTTPS address, or `http://localhost:5150` in development. Prompts expire after
  five minutes or a web service restart. nginx limits how often one address can start a
  sign-in.
- **User verification** is required when adding and using a passkey. If m8r says the provider
  didn't confirm your identity, enable user verification for passkeys in your password manager
  or use your device's screen lock. Check **Passkeys** under **Settings** to confirm that
  registration succeeded. A password manager can save its copy before m8r accepts the
  registration.
- **A session** covers everything: the pages, and the API. One that a passkey started ends 7
  days after its last use, and 30 days after its start at the latest. Sign in again then. A
  use is a request of yours that m8r lets through, or what you type in a terminal. A page
  that's only open is none, whatever it shows: a terminal that nobody types in, or what a run
  prints. Such a page makes a request, and so a use, only when it lost its connection and
  connects again. What another site's page loads from m8r is none either. m8r writes a use
  down once a minute at most, so the 7 days can be a minute short. A session that a sign-in
  code started ends 8 hours after its start.
- **The Passkeys page lists the sessions** that are live, this browser's among them: each
  with its passkey, and when it was created, when it was last used, and when it expires at
  the latest. A session's passkey is the one that started it, or the first one that it
  added: a sign-in code's session has none until then, and the list goes on saying that a
  sign-in code started it. **End** ends one. **Sign out** ends
  this browser's. **Sign out everywhere** ends them all, and every sign-in code that's out. A
  session that ends opens nothing from then on, whoever has its cookie: no page, nothing of
  the API, and no static file. Each terminal and each run's output that it has open ends with
  it, and so does each sign-in code that it made.
- **Removing a passkey** prevents future sign-ins with it, and ends its sessions, with the
  sign-in codes that they made. If you lose a device, sign in on another one and remove its
  passkey. Then remove each passkey that you don't know, whatever its name: whoever has the
  device can add one. Look at the list of sessions, and end one that you don't know. Look
  at **Connections** too, and revoke one that you don't know: a session can approve a
  connection, and the end of a session ends no connection. A share link that the session
  made is good for its 72 hours, and only a new secret ends it before that. Only a signed-in
  browser manages the passkeys, the sessions and the sign-in codes: m8r refuses such a
  request from a token, whatever its scope.
- **A sign-in code** is for a device that has no passkey yet: your first one, a new one, or
  one whose passkey is gone. `m8r code` prints one on the server, and so does **New sign-in
  code** on the Passkeys page of a signed-in browser. A code is eight letters, as `kfmt-wrpx`.
  Type it on the sign-in page, under the passkey button. Capitals, spaces and the hyphen don't
  matter, and an `i` or a `1` is read as `l`. It works one time, for 10 minutes. m8r then
  shows the Passkeys page: add a passkey for the device there, since the code is spent and its
  session ends after 8 hours. The session is that passkey's from then on, and ends when it
  did before. Until it has a passkey, its Passkeys page makes no sign-in code. A new code
  doesn't end one that was made before, and 10 can work at one time: one more ends the
  oldest of them, so whoever asks always gets a code. A code that a session
  made ends with that session, so use it before you sign that browser out. The Passkeys
  page says how many codes work now, those of `m8r code` too. `m8r code` also prints an
  address with the code after a `#`. That address types the code for you, and you select
  **Sign in with a code**. m8r checks few wrong codes (see [Security](#security)).
- **A phone's home screen** can hold m8r: choose **Add to Home Screen** in the phone's
  browser. m8r then opens in a window of its own, with its icon and its colors. Sign in there
  with a passkey, or type a sign-in code.
- **A run's own token** is the agents' way in. m8r gives each run one, with the API's
  address: `$M8R_TOKEN` and `$M8R_URL`. It covers the watchlist (scope `watchlist_items`),
  lets the run publish artifacts, and works while the run is in progress.
- **A connection** is what you approve for an OAuth client, such as Claude (see below). Its
  token covers the connection's scope at the MCP endpoint, and nothing else: the pages and the
  API refuse it. **Connections**, a tab under **Settings** (`/connections`), lists each
  connection with its client's name, its scope, and when it was created and last used.
  **Revoke** ends one at once. Only a session or a token with scope `all` gets that page.
- **A token** is for another program (see below). You make it on purpose, for a scope, and it
  works until you revoke it. A program that speaks MCP uses a connection, so nothing needs a
  token until you write a program of your own. A token covers its scope: the API's part of
  each resource that the scope names, and that resource's pages too. `/tasks` and
  `/api/tasks` are both `tasks`. Only `all` covers the errors, which tell of every
  part of m8r: a page shows them to no other token. Only `all` covers the settings too: no
  scope names them. A run's own token and a share link never open them. Only `all` covers
  the terminals as well: a terminal is a shell of the account that m8r runs as. The same
  goes for the tools, whose commands run as that account.
- **A share link** gives whoever opens it 72 hours to read one run's command, prompt, input,
  output and attached artifacts. The guest can open an HTML attachment in its own tab
  until the same link expires. The link starts no session, grants no access to dashboards
  or other runs, and allows no changes. Hosted links keep the provider's access rules.
- **A change on a session must come from m8r's own pages.** A browser sends a session's
  cookie with every request to m8r, whichever site's page makes the request. So m8r looks at
  where a request comes from, as the browser says it, before a session changes anything. The
  browser's `Sec-Fetch-Site` must say `same-origin`. Where a browser sends no such header,
  its `Origin` must be m8r's own address whole: the scheme, the host and the port. That
  address is `https://` and the FQDN of the Settings page, where a change restarts m8r (see
  [Settings](#settings)), or `HOST` while the page has no FQDN. In development it's
  `http://localhost:5150`. A request that has neither header changes nothing. A token needs
  none of this: it's in a header, which no other site can make a browser send. With `curl`
  and a session's cookie, send `-H 'Sec-Fetch-Site: same-origin'`. A WebSocket on a session
  must come from m8r's own pages too, by the same rule. A terminal's page talks to its
  terminal over one, and a browser opens one to any site, with the cookie. The requests that
  sign someone in must come from m8r's own page as well.
- **Rotating the secret** ends every session, share link and sign-in code, and the token of
  each run in progress. Delete `/var/lib/m8r/data/secret` and run `m8r restart`: the
  container makes a new one as it starts. If `M8R_SECRET` is in `/etc/default/m8r`, that one
  counts and not the file: change it there. Enrolled passkeys and API tokens remain. A
  connection ends at its next refresh, within the hour for a client in use: the secret seals
  each refresh token. Connect each client again. Only a secret that someone else may have
  needs this. A lost device doesn't: do what **Removing a passkey** says above. The one
  thing that only a new secret ends is a share link before its 72 hours.

## The API and Duet

Programs use m8r through its API (`/api`) or its MCP endpoint (`/mcp`), with a token in the
`Authorization` header. A page's script uses the API too, with the page's session. The MCP
endpoint takes a token and nothing else: one that you made, or one that a client got when it
signed in with OAuth.

```sh
m8r task token name:duet scope:watchlist_items,repos,runs   # prints the token, this one time
m8r task tokens                                             # lists them
m8r task revoke name:duet                                   # ends one
```

- **A scope** says what a token covers: `all`, or one or more of `watchlist_items`, `repos`,
  `tasks`, `runs`, `dashboards` and `artifacts`, with commas between them. A token for
  `tasks` can write a command that runs as the account. Give each token the least it needs.
  No scope names the errors, the settings, the tools, the connections or the terminals: only
  `all` covers them. m8r keeps a SHA-256 digest of each token.
- **The API** takes and gives JSON:

  ```sh
  curl https://m8r.schmit.net/api/watchlist_items -H "Authorization: Bearer $TOKEN"
  curl https://m8r.schmit.net/api/watchlist_items -H "Authorization: Bearer $TOKEN" \
    --json '{"url": "https://github.com/o/r/pull/7", "action": "review"}'
  curl -X PATCH https://m8r.schmit.net/api/watchlist_items/1 -H "Authorization: Bearer $TOKEN" \
    --json '{"priority": "high"}'
  curl -X DELETE https://m8r.schmit.net/api/watchlist_items/1 -H "Authorization: Bearer $TOKEN"
  ```

  `repos` and `tasks` work the same way. A column goes by its own name. A `POST` of a
  watchlist item whose URL is already there and a `PATCH` by id both update only the fields
  supplied. Set `"action": ""` to clear an action. The URL determines `repo` and `category`.
  Combine list filters as in `?category=issues&repo_id=1&priority=high&action=work&q=login`.
  Omit `action` for all actions or send `action=` for done items. The MCP tools accept the
  same fields and filters. A repo has a `path` and a `url`. Where m8r manages its account, a
  `POST` of a repo needs only the `url`, and m8r clones it (see [Repos](#repos)). A task's
  `repos` and `schedule` are arrays. Identify repos by their paths. A task with no `schedule`
  runs only
  when asked, and the list has the tasks with no `schedule` first, as the page has. A task's
  `builtin` is true for one that m8r keeps by its name (see [Tasks](#tasks)): a `PATCH` of
  it changes only `schedule` and `enabled`, and a `DELETE` is refused, each with a 400 that
  says so. Set a task's
  `action` to `"all"` (default), `"triage"`, `"review"`, `"work"` or `""` (done). With a
  blank `category` the prompt gets no items and `action` must be `"all"`.
  A task's `enabled` is true or false. Its `next` is null while it's false, and when it has
  no times. `POST /api/tasks/<id>/run` queues the task's runs and answers with them. It takes
  a `prompt`, the runs' own, and `repos`, the ones of the task's repos to run in. Both are
  optional. With `repos` left out, or null, a run starts in each of the task's repos. With no
  body, each of those runs has no prompt of its own either. m8r refuses a body that isn't an
  object, or that has any other field, so a misspelled `repos` doesn't start a run in each
  repo.

  ```sh
  curl https://m8r.schmit.net/api/tasks/3/run -H "Authorization: Bearer $TOKEN" \
    --json '{"prompt": "Find out why the login test is flaky.", "repos": ["o/r"]}'
  ```

  `/api/runs` can be read. A run has its own `prompt`, blank when it has none. One run, by
  its id, also has its `input`, which is what its command got on stdin, and its `output`.
  `GET /api/runs/<id>/output` sends what a run prints as it comes, as server-sent events,
  until the run is over: `start`, then `raw` (more of the text) and
  `step` (a step as HTML, with its `id`, and `open` while the agent writes it), `started`
  once, when the run is in progress (at the start of a run that waited, or after the first
  events of a run that had started before), and `over`. The stream ends with no `over` when
  the session that opened it ends, or its token is revoked: m8r asks again every 5 seconds. A
  guest's stream lasts as long as its run. What can't be saved comes back as a 400 with the
  reason in `description`.
- **The settings** are one record, at `/api/settings`, for a token with scope `all`. `GET`
  gives `username`, `dotfiles_repo`, `repos_dir`, `ssh_public_key`, `fqdn`, `memory_limit_gb`,
  `tools_updated_at` and `restart`. `tools_updated_at` is when the last update of the tools
  ended: only an update sets it, and a save of another `dotfiles_repo` clears it. `PATCH`
  changes `username`, `dotfiles_repo`, `repos_dir`, `fqdn` and `memory_limit_gb`, only the
  fields supplied, and answers the same way. `memory_limit_gb` is a whole number, or `null`
  for no value. The body is an object, and
  m8r refuses a field that it doesn't know, by its name (422): a misspelled one, or a key. It
  refuses a `memory_limit_gb` that is text, such as `"16"`, the same way. Nothing gives or
  takes the private key.

  ```sh
  curl -X PATCH https://m8r.schmit.net/api/settings -H "Authorization: Bearer $TOKEN" \
    --json '{"repos_dir": "~/git", "memory_limit_gb": null}'
  ```

  `restart` says what the record means for m8r, where m8r manages its account (see
  [Settings](#settings)). It's `now` in the answer to a change that restarts m8r: m8r ends when
  the answer is out, and it's up again some seconds later. It's `waits` while a change waits
  for a restart, because something was in progress that a restart would end. It's blank when
  nothing waits.
- **Publishing** takes `POST /api/artifacts` with a `name` and either `html` (a self-contained
  page) or `url` (HTTPS). A run token identifies the run automatically. Supply `dashboard` to
  publish to that dashboard instead. A token with scope `artifacts` can publish to dashboards
  by name. A dashboard name is required outside a run. The response gives the artifact
  `id`, `name`, `dashboard_id` and `run_id`, with one of those last two null.

  ```sh
  curl https://m8r.schmit.net/api/artifacts -H "Authorization: Bearer $TOKEN" \
    --json '{"name":"Open reviews","dashboard":"Daily","html":"<h1>All clear</h1>"}'
  ```

  The `dashboards` scope opens the home page and manages dashboards and their contents.
  A bearer token needs both `runs` and `artifacts` to view or remove a run's artifacts or
  get a share link. The run JSON and MCP reports omit artifacts.
- **A terminal** has a WebSocket, which its page opens: `GET /api/terminals/<id>/socket`. m8r
  sends what the terminal prints as binary messages, and two events as text. `{"event":
  "start", "at": 0}` comes first, and again to a page that fell behind by more than m8r
  keeps: what follows starts anew, and `at` is how many bytes the terminal had printed
  before it. `{"event": "ended", "exit_status": 0}` comes last, with a null status if a
  signal ended the terminal. The page sends what you type as binary messages, of 64 KiB at
  most, and two things as text. One is its size, `{"rows": 24, "cols": 80}`. The other is
  what its terminal answered by itself to a question from a program, `{"answer": "…",
  "at": 12}`. This `at` is the question's place: how many bytes the terminal had printed
  before the last ESC byte of the question, counted on from the `at` of `start`. Each page
  gives a question the same place, and m8r takes the first answer to a question. m8r sends
  a ping every 20 seconds. Before it takes a message, and every 5 seconds, it asks again
  whether the session or the token that opened the socket still covers the terminals, and
  ends the socket when it doesn't. When a session ends, m8r ends its sockets at once, and
  its cookie opens no new one. The terminals themselves have no API: the pages open and close
  them.
- **The MCP endpoint** keeps the watchlist, as tools: `list_watchlist_items`,
  `add_watchlist_item`, `update_watchlist_item` and `remove_watchlist_item`. Three more tools
  only read: `list_repos` shows the repos that m8r works in, and `list_runs` and `get_run`
  show the runs: each with its own `prompt`, and one run with its `input` and `output` too.
  No tool changes a repo, a task or a run, and none starts a run: the pages
  and the API do that. It speaks streamable HTTP with no sessions. A client sees the tools of
  its token's resources, and no others. Each tool says whether it only reads and whether it
  removes something, which a client's approval step goes by.
- **A client signs in with OAuth,** as the Model Context Protocol's authorization
  specification has it (revision 2026-07-28). m8r takes a client that names itself by a
  Client ID Metadata Document: the client's `client_id` is the HTTPS address of a document
  that describes it, and m8r reads the document there. Claude does that: claude.ai, its
  desktop and mobile apps, and Claude Code. m8r has no client registration, so a client that
  has no such document uses a token (see below). So does a client whose document has a
  redirect URI that m8r doesn't take: each one is an `https` address, or an `http` address on
  the client's own computer. Give the client the endpoint's address,
  `https://m8r.schmit.net/mcp`, and nothing else:

  1. The client reads at m8r where to sign in. It sends your browser to m8r's consent page,
     with the address of its document.
  2. Sign in, if m8r asks. After a passkey, the consent page loads by itself. A sign-in code
     opens the Passkeys page: add the passkey there, then start the client's sign-in again.
  3. m8r reads the client's document. The page says who asks: the host of the document in
     its headline, then the client's name as the document gives it, and the redirect URI
     that your browser goes back to. Check them, and approve only what you started yourself.
  4. The page lists the scopes that the client asked for, of `watchlist_items`, `repos` and
     `runs`. Clear the ones that it doesn't need, and select **Approve**. **Deny** sends your
     browser back with a no.

  The client then has a connection. It works until you revoke it on the **Connections** page,
  or until the client stays away for 90 days.
- **A connection** covers the MCP tools of its scope, and nothing else of m8r. With
  `watchlist_items` a client keeps the watchlist, with `repos` it reads the repos, and with
  `runs` it reads the runs: each one's own prompt, its input (what its command got) and its
  output (what its command printed). A connection has no other scope. Its token
  doesn't open the API, where a token of your own with scope `repos` also changes the repos.
  A tool outside the scope is no tool to that client, and m8r doesn't tell a client to come
  back for more scope (it sends no `insufficient_scope`). To change the scope, revoke the
  connection and connect the client again.
- **Claude Duet** connects with OAuth. In Claude's settings, add a custom connector with the
  URL `https://m8r.schmit.net/mcp`, and approve it on m8r's consent page. With all three
  scopes it keeps the watchlist, and reads the repos and the runs. With `watchlist_items`
  alone, it sees the watchlist's four tools and nothing else of m8r.
- **Claude Code** on another computer connects the same way. Add the endpoint, then start
  the sign-in with `/mcp` in Claude Code:

  ```sh
  claude mcp add --transport http m8r https://m8r.schmit.net/mcp
  ```

  Claude Code gets its answer on the computer that it runs on, and the consent page says so.
- **A token of your own works too,** and it's the way in for a client that has no document
  of its own. The client sends a fixed header: `Authorization: Bearer <token>`, or
  `--header "Authorization: Bearer $TOKEN"` for Claude Code. Make it a token for
  `watchlist_items,repos,runs`, or for less.

- **A run needs no token of yours.** m8r gives each run one of its own, in `M8R_TOKEN`
  (see [Access](#access)).

## Updating

### Into the container

Until this update, m8r ran on the host: as the user `m8r`, in the units `m8r-web` and
`m8r-scheduler`, with its database in `/var/lib/m8r` and that user's home in `/home/m8r`. It
now runs in a container, as an account with your username, and the host's `m8r` user goes
away. `install` doesn't move what you have, and changes nothing until you have: you do it
once, in this order. m8r is down from step 1 to step 6. The pull changes the files that the
firewall and nginx load when they start next, so don't stop half way.

The firewall kept the `m8r` user off the LAN and the router's services. It doesn't keep the
container off them: an agent now reaches all that the router reaches (see
[Security](#security)).

Before you start, `cat /etc/subuid /etc/subgid` must show no range that reaches 1000000 to
1065535, which are the container's ids on the host. A line there is `name:first:count`. If
one does, that user's own containers could read m8r's files: stop here, or move that range
first (`sudo usermod --del-subuids first-last --add-subuids first-last name`, and
`--del-subgids` and `--add-subgids` the same way; what that user's containers have on disk
then has the wrong owner).

1. Wait until `m8r task runs` shows no run. Then stop m8r, as it is now, for good, and keep a
   copy of its database, with the files beside it, outside the directories that step 3 moves:

   ```sh
   sudo systemctl stop m8r-web m8r-scheduler
   sudo systemctl disable m8r-web m8r-scheduler
   sudo install -d -m 700 /var/lib/m8r-before
   sudo sh -c 'cp -a /var/lib/m8r/m8r.sqlite* /var/lib/m8r-before/'
   ```

   If you pulled already, the `m8r` command is the new one, and can't list the runs:
   `ps -u m8r` shows a run's agent while one is in progress. Nothing else may run as the
   `m8r` user from here on, such as a shell that you left open: `ps -u m8r` must show no
   process.

2. Get the update, as `gns`, in `/srv/hyperion`. Note the commit that the first line
   prints: the way back needs it. Don't run `install` yet.

   ```sh
   git rev-parse HEAD
   git pull
   ```

3. Move the data and the home to where the container keeps them, and give them to the
   container's account, which is uid and gid 1001000 on the host. `gns` is the account's name
   here: the user who runs `sudo ./install`.

   ```sh
   sudo sh -ec '
     if [ ! -f /var/lib/m8r/m8r.sqlite ] || [ ! -d /home/m8r ] || [ -e /var/lib/m8r-data ]; then
       echo "Nothing is moved: the old layout is not here, or /var/lib/m8r-data is." >&2
       exit 1
     fi
     mv /var/lib/m8r /var/lib/m8r-data
     install -d /var/lib/m8r/home
     mv /var/lib/m8r-data /var/lib/m8r/data
     mv /home/m8r /var/lib/m8r/home/gns
     ln -s gns /var/lib/m8r/home/m8r
     chown -R 1001000:1001000 /var/lib/m8r/data /var/lib/m8r/home/gns
   '
   ```

   Paste the block whole. It moves nothing unless the database and the home are where they
   were, so a second run stops at its first line.

   The link keeps `/home/m8r` good in the container, where the home is `/home/gns`: git
   worktrees and tools keep full paths. The home stays as it is, with its `.ssh` and the
   modes of its files. On one filesystem, the moves take no time. The
   `chown` goes by the number of files, and not by their size: a test VM on an SSD did 250,000
   files a second. So 80 GB of clones takes seconds there, and minutes on a slow disk. To
   count the files before you start: `sudo find /home/m8r | wc -l`.

4. Keep the secret, so that the share links that are out stay good. Without this step, the
   container makes a new secret. Every session ends at this update either way (see below).

   ```sh
   sudo grep -q "^M8R_SECRET=." m8r/.env &&
     sudo sed -n "s/^M8R_SECRET=//p" m8r/.env |
     sudo setpriv --reuid=1001000 --regid=1001000 --clear-groups \
       sh -c 'cd /var/lib/m8r/data && umask 077 && rm -rf secret.new && cat >secret.new &&
         test -f secret.new && test -s secret.new && mv -T secret.new secret' &&
     sudo rm m8r/.env
   ```

   The container's account writes the file, and not root: an agent could have left a link
   at that name. The secret gets its name only when it is a file with something in it, and
   `m8r/.env` goes only after that. The first line stops the block when `m8r/.env` has no
   secret, so a second run changes nothing.

5. Load the firewall and the site, as in "Deploying", step 2. The new site sends requests
   to the container, and passes a WebSocket on to m8r, which a terminal's page needs.

6. Run `sudo ./install`. It builds the image, which takes a few minutes, writes
   `/etc/default/m8r` with your username and m8r's address in it, for the first start, and
   starts the container. Before that start, it copies the database to `/var/lib/m8r/backup`.
   The new m8r migrates the database as it starts. From here on, an enabled task starts at
   its time, with the tools that the account's home has.

7. Check. `m8r status` shows the container. Sign in with a passkey, or with a sign-in code
   from `m8r code` on a device that has none: the pages show your tasks and runs. In
   `m8r shell`, you are `gns` in `/home/gns`, with your clones (`git worktree list` in one
   shows its worktrees at their old paths), and each tool is there and logged in:
   `gh auth status`, `glab auth status`, `claude --version`. A tool that was a Debian package
   of the host isn't in the container: see "Deploying", step 4. A headless browser now needs
   `--no-sandbox` (see [Security](#security)): give it that where a tool or a prompt of yours
   starts one. **Settings** shows the SSH public key of the account: the one of the home's
   `~/.ssh/id_ed25519`, if the home has that key. With no key there, m8r made a new one, and
   your forges need it. m8r takes no key that has a passphrase (see [Settings](#settings)).

8. Remove what's left on the host: the user, the build directory, and Rust, which the host
   needed only for m8r. First, `sudo find / -xdev -user m8r` shows what the user still owns
   outside the directories that you moved. The copy of step 1 is among it: remove it when
   you no longer need a way back. What it shows under `/var/lib/containers` is the image's
   own: leave it.

   ```sh
   sudo userdel m8r
   rm -rf m8r/target
   ~/.cargo/bin/rustup self uninstall
   ```

   `install` put rustup in your home and left your `PATH` alone, so the last command names it
   by its path. It asks before it removes anything.

If a step goes wrong and you can't put it right, go back to the m8r on the host, which you
can until step 8. Paste this whole, as `gns` in `/srv/hyperion`, with the commit that step 2
printed in place of `the-commit-of-step-2`. `git reflog` shows that commit too, in the entry
before the pull.

```sh
sudo systemctl stop m8r m8r-network m8r-backup.timer
sudo podman rmi --ignore localhost/m8r localhost/m8r:next &&
  git checkout the-commit-of-step-2 &&
  sudo sh -ec '
    if [ -f /var/lib/m8r/m8r.sqlite ] && [ -d /home/m8r ]; then exit 0; fi
    if [ ! -f /var/lib/m8r/data/m8r.sqlite ] || [ ! -d /var/lib/m8r/home/gns ] ||
      [ ! -f /var/lib/m8r-before/m8r.sqlite ] || [ -e /home/m8r ] ||
      [ -e /var/lib/m8r-new ]; then
      echo "Nothing is moved: this needs the layout of step 3 and the copy of step 1," \
        "and no /home/m8r and no /var/lib/m8r-new." >&2
      exit 1
    fi
    mv /var/lib/m8r /var/lib/m8r-new
    mv /var/lib/m8r-new/data /var/lib/m8r
    mv /var/lib/m8r-new/home/gns /home/m8r
    chown -R m8r:m8r /var/lib/m8r /home/m8r
    mv /var/lib/m8r/m8r.sqlite* /var/lib/m8r-new/
    cp -a /var/lib/m8r-before/m8r.sqlite* /var/lib/m8r/
    [ -e m8r/.env ] || (umask 077 &&
      echo "M8R_SECRET=$(runuser -u m8r -- head -n 1 /var/lib/m8r/secret)" >m8r/.env)
  ' &&
  sudo ./install &&
  sudo nft -c -f /etc/nftables.conf && sudo systemctl reload-or-restart nftables &&
  sudo nginx -t && sudo systemctl reload nginx
```

The first line says "Failed to stop" for a unit that isn't there, and the block goes on. The
image goes, so that the next try copies the database before the new m8r migrates it:
`install` makes that copy only when the container gets another image than the one it has.
The part in quotes is step 3 backwards. It moves nothing unless the layout is as step 3 left
it, and does nothing where step 3 didn't run. It puts the database of step 1 back, and keeps
the one that the new m8r had in `/var/lib/m8r-new`. If step 4 took the secret out of
`m8r/.env`, it goes back in: the `m8r` user reads it, and not root, as in step 4.

Before another try, `git checkout master`. Step 2 then prints the new commit, so keep the
one that you noted the first time: the way back needs that one. `/var/lib/m8r-new` and
`/etc/containers/networks/m8r.json` are left over: you may remove them.

### The database, the pages and the API

A schedule is a task now: it runs at its times, or when asked. The update gives it that name
everywhere, and nothing answers to the old one. Back up SQLite before updating. Update when no
run is in progress: the m8r that's still running doesn't know the new names.

- **The database:** the table `schedules` is `tasks`, and `schedule_repos` is `task_repos`.
  The column `schedule_id` is `task_id`, in `task_repos` and in `runs`. The migration keeps
  every row and its id. `when` gets a blank default, and is the last column of `tasks`.
- **The pages** are at `/tasks`. Nothing is at `/schedules` any more.
- **The API** is at `/api/tasks`. A run's JSON has `task_id` where it had `schedule_id`, from
  the MCP tools too. Change your scripts: nothing is at `/api/schedules` any more.
- **Tokens:** the scope `schedules` is `tasks`. The migration renames it in the tokens that
  you have, so they cover what they did. Name `tasks` when you make a new one.
- **Errors:** the subjects `schedule <id> in <repo>` and `schedules` are `task <id> in <repo>`
  and `tasks`. The migration renames them in the errors that you have, open and cleared.
- **Two changes:** `when` may be blank, for a task that runs only when asked. A task that's
  removed takes its queued runs with it: they no longer start and fail.
- **A run's prompt and its input:** a run can have a prompt of its own, so `runs.prompt` is
  that one now. What a run's command got on stdin, which `runs.prompt` held, is in
  `runs.input`: the migration renames the column, so each run keeps its text there, and the
  new `runs.prompt` is blank in every run that you have. A run's JSON has `input` where it
  had `prompt`, from the MCP tools too, and its `prompt` is the run's own. A run in a list has
  `prompt` too. Change a script that read `prompt` for what a command got: it's `input`.
- **"Run now" is "Run",** and it asks for the run's prompt and its repos before it queues
  anything. `POST /api/tasks/<id>/run` with no body does what it did. The prompts of the
  tasks that you have need no change: one that doesn't name `{{ run_prompt }}` gets a run's
  prompt at its end.

The same migration adds the settings record, and a repo's path is from its repos dir now, no
longer from the home (see [Settings](#settings)). The repos dir starts as `~/git`, and the
migration writes each path again so that it names the directory that it did:

- `~/git/group/project` and `git/group/project` become `group/project`.
- Another path that starts with no `/` and no `~` gets `~/` before it: `src/project` becomes
  `~/src/project`.
- A path that starts with `/` or `~` stays. One with `~//` was a full path, and it's written
  as that path: `~//srv/project` becomes `/srv/project`.

What goes with that:

- **Copies of a path** change the same way: a run's `repo`, and the subjects `repo <path>` and
  `task <id> in <path>` of the errors, open and cleared. Where two open errors get one
  subject, they were about one clone: the newer one stays open.
- **Two repos that get one path** stop the migration, and nothing changes. Remove one of
  them, and update again.
- **The API, the MCP tools and `{{ repo }}`** give the new paths. Where you name a repo, a
  path such as `~/git/group/project` still finds it. One such as `git/group/project` no
  longer does: write `group/project`.
- **A prompt that uses `{{ repo }}` as a directory**, as in `cd {{ repo }}`, no longer
  finds it: it got `~/git/group/project`, and it gets `group/project`. A run starts in its
  clone, so take the directory out of the prompt.
- **Passkeys** is a tab under Settings. Its pages stay at `/passkeys`.
- **`M8R_MANAGED`** is `true` in m8r's image, so m8r manages its account from its first
  start in the container (see [Settings](#settings)). Elsewhere it's `false` unless you set
  it: m8r keeps the settings, and manages no account.
- **`HOST`** is the first start's value, where m8r manages its account. On hyperion it's
  `https://m8r.schmit.net`. The first start there puts `m8r.schmit.net` in the record as its
  FQDN, with no step of yours, and writes the file `fqdn`. After that the record rules: change
  the name on the Settings page, and not in `/etc/default/m8r`. The memory limit GB starts
  with no value, which is 62.5% of the system's memory.

Before you roll this migration back, give each task that has a blank `when` a time, or remove
it: the release before never runs such a schedule, and can't save it unchanged.
Rolling this migration back gives the tables, the scope and the subjects their old names. It
writes each path from the home again, with the repos dir before it, and drops the settings
record with its SSH key: the key's files stay in the home. It drops each run's own prompt
too, and `runs.input` is `runs.prompt` again, with each run's text. A run that waits with a
prompt of its own goes with it: the release before would start that run without what it was
asked.

The MCP endpoint takes OAuth now, so a client that can't send a fixed header can connect. The
update adds two tables with no rows, `oauth_clients` and `connections`: nobody is connected
until you approve it, and your tokens work as they did. To move a client such as Duet to
OAuth, add its connector again with no request header, approve it on the consent page, and
revoke its token: `m8r task revoke name:duet`. For a consent page, m8r now reads the client's
document at the client's host, over HTTPS, on port 443 unless the document's address names
another. Rolling the migration back drops both tables, and each client then signs in anew.

The way to sign in changed too. A passkey signs a device in, and a sign-in code takes the
place of the access link:

- **Every session ends at the update.** Sign in again with a passkey. On a device that has
  none, use a sign-in code: `m8r code`.
- **The access link is gone,** and `m8r task link` with it. A token in a page's address is a
  share link now, and nothing else: an access link that's still out opens nothing.
  `m8r code` prints a sign-in code (see [Access](#access)).
- **A session has a new life:** 7 days after its last use and 30 days at most for a passkey's,
  where it had 8 hours. A sign-in code's has 8 hours. The Passkeys page lists the sessions,
  and ends them.
- **The database:** the same migration adds the tables `sessions` and `sign_in_codes`, with no
  rows, and drops `used_links`. Rolling it back drops the two, which ends every session and
  code, and makes `used_links` again with no rows. The release before then takes its access
  links and its sessions again, and no longer knows which one-time links were used. If you
  go back, rotate the secret first (see [Access](#access)): that ends them all.
- **`auth.session.max_age` is gone** from `config/*.yaml`: a session's life is in
  `models::sessions`, and each cookie lasts as long as its session can.
- **m8r reads `X-Forwarded-For`** to count the wrong sign-in codes of one address
  (`remote_ip` in `config/*.yaml`). The nginx site sends that header, and now limits how
  often one address sends a code. Behind another proxy, make sure that the proxy writes the
  header's last entry itself.
- **m8r's address must be the one in the browser's bar,** with its scheme, and its port if
  it shows one: `https://` and the FQDN of the Settings page, or `HOST` while the page has
  no FQDN. Where a browser sends no `Sec-Fetch-Site`, m8r compares the request's `Origin`
  with that address, and no longer with the request's own host: Chrome's WebSocket to a
  terminal is such a request. On hyperion the first start takes `m8r.schmit.net` from
  `HOST`, which is right as it is.
- **A run's output stream** (`GET /api/runs/<id>/output`) ends when the session that opened
  it ends, or its token is revoked.

m8r installs and updates the account's tools now, from the dotfiles repo of the settings (see
[Tools](#tools)):

- **Nothing changes until you name a dotfiles repo.** The settings start with none, so m8r
  has no tools to look after, and the home stays as you set it up. To hand the tools over,
  add an `m8r.toml` to the root of your dotfiles repo, and push. Give the repo's address on
  the Settings page, and choose **Update now** on the Tools page. Where the home has the
  dotfiles in the repos dir already, under the repo's name, m8r clones nothing: it pulls
  there, if that clone's `origin` is the repo that you gave. Commit or take back what that
  clone has of its own first: changes there are an error.
- **The checkout of the dotfiles repo is no repo of the Repos page.** If you have a repo
  there for that clone, remove it or change its path before you name the dotfiles repo: the
  settings refuse a dotfiles repo whose checkout is a repo's clone. For a task that works on
  your dotfiles, clone them a second time at another path.
- **Tools** is a tab under Settings, at `/tools`. Only a session or a token of scope `all`
  gets it.
- **The Repos page clones a repo** in a terminal, where m8r manages its account. git clones
  to `<the directory>.cloning` first, so no repo's directory can have a name that ends with
  `.cloning` (see [Repos](#repos)).
- **The database:** the same migration adds the table `tools`, with no rows, and the column
  `settings.tools_updated_at`, with no value. Rolling it back drops both. Nothing else is
  lost: the dotfiles repo says which tools there are, and m8r asks them again.
- **`GET /api/settings`** has `tools_updated_at` too.
- **A restart** has the updates of the tools to look at now: [Settings](#settings) says
  what **Restart m8r** in the pages does under one, and [Tools](#tools) what `m8r restart` on
  the host does.

For the action migration, wait for active runs to finish and back up SQLite before updating.
Requested issues become `triage`, requested PRs/MRs become `review` and unchecked items
start with a blank action. Update API and MCP callers to send `action`. Rolling the
action migration back drops dashboards, artifacts and passkeys, and reduces all pending
actions to a single boolean.

Existing tasks start with `action` set to `all`. Before the next run, set each
task's action filter and replace `action_watchlist` or `requested_watchlist` with
`watchlist` in its prompt. Use `watchlist_items` for loops and `item.action` for each
item's action. The built-in midnight cleanup also applies to existing done items.

### Schedule, builtin tasks and m8r's own tools

A task's `when` is its `schedule` now, in the database, the pages, the API and the MCP
tools. Nothing answers to `when` any more: change your scripts. The migration renames the
column, and keeps every task.

- **`update_when` is gone from `m8r.toml`.** The tools update as the run of the builtin task
  `update tools` (see [Tasks](#tasks)), which the first tick after the update makes, with
  the schedule `every day at 04:00`. m8r refuses a file that still has the key, as it does
  any key that it doesn't know. Take it out, or say the time as a task:

  ```toml
  [[tasks]]
  name = "update tools"
  schedule = "every day at 04:00"
  ```

- **m8r installs four tools by itself**: `claude`, `codex`, `gh` and `glab`, into the
  account's home at the first update (see [Tools](#tools)). A tool of your `m8r.toml` with one
  of those
  names keeps its own commands.
- **The update of the tools clones the dotfiles repo**, with nobody there. A repo that isn't
  cloned yet is no error any more.
- **Rolling the migration back** gives the column its old name, and removes the task
  `update tools`. The other builtin tasks stay, as ordinary ones.

### Every update

As `gns`, in `/srv/hyperion`: `git pull && sudo ./install`. `install` builds the new image.
If no run is in progress or waits, it then copies the database to `/var/lib/m8r/backup`, and
starts the container again with the new image. The new m8r migrates the database as it
starts, so an older m8r never serves a newer database. If a run is in progress, `install`
says so, and the container keeps the image that it has, over a reboot too, until you give it
the new one. An update of the tools, or a tool's **Install** or **Update** in a terminal,
counts as a run here (see [Tools](#tools)):

```sh
m8r restart          # waits for the runs to end, and then does the same
m8r restart --now    # doesn't wait: the run in progress fails
```

If the update changed the firewall or the nginx site, load them as in "Deploying", step 2.

A migration can move data so that it can't be taken back. The copy from before the update
is `/var/lib/m8r/backup/m8r-update-<time>.sqlite`: to go back to it, see
[When something is wrong](#when-something-is-wrong).

## On hyperion

The app is in `m8r/` in this repo, and its host files are in `src/` like everything else.

- **One container, one unit.** `m8r.service` runs the image `localhost/m8r` with podman, as
  root's container: podman makes the unit from
  [m8r.container](../src/etc/containers/systemd/m8r.container). In it, one
  `m8r-cli start --scheduler` serves the pages and runs the ticks. The agents are its
  children, and so are the terminals' shells: a restart ends the terminals. systemd starts
  the container at boot, and again whenever it ends.
- **The account.** The container starts in its [entrypoint](container/entrypoint), as its
  root. The entrypoint makes the account, with uid 1000 and bash as its login shell, and then
  becomes it for good: from then on nothing in the container is root, and nothing can become
  root. There's no `sudo`. The account's name is your username: `M8R_USERNAME` in the
  settings, until m8r writes another to `/var/lib/m8r/data/username`. Its home is
  `/home/<username>`. When the name changes, m8r ends, the container starts again, and the
  entrypoint moves the home and leaves a link at the old path.
- **On the host, the account is nobody.** The container has ids of its own. Its root is uid
  1000000 on the host, and the account is 1001000: no user of the host.
- **What stays** is two directories of the host: `/var/lib/m8r/data`, which is `/data` in the
  container (the database, the locks, the secret, and what a run prints while it's in
  progress), and `/var/lib/m8r/home`, which is `/home`. All else in the container comes from
  the image, new at each start.
- **The image** is a Debian with git, a C compiler, Python and the like (see the
  [Containerfile](Containerfile)), and m8r. `install` builds it. `M8R_PACKAGES` in the
  settings adds Debian packages. `install` asks for Debian's newest base image each time,
  and builds on it: that is how the packages in the image get their updates.
- **The settings** are in `/etc/default/m8r`, which `install` writes once and then leaves to
  you: where m8r is reached (`HOST`), the account's name (`M8R_USERNAME`), the agent's
  command (`M8R_AGENT`), and the packages (`M8R_PACKAGES`). They are the container's
  environment. After a change, run `m8r restart`. `HOST` and `M8R_USERNAME` are the first
  start's values: m8r then keeps the name that it's reached at (FQDN) and the username on
  its Settings page, and those rule. The container reads them at each start, from
  `/var/lib/m8r/data/fqdn` and `/var/lib/m8r/data/username`, which m8r writes. m8r takes
  the name from a `HOST` that is `https://` and a name, and no more. A `HOST` with a port
  or a path stays m8r's address until the Settings page has an FQDN.
- **The secret** signs the sessions' cookies, the share links and the runs' tokens, and seals
  the sign-in codes and the refresh tokens. The entrypoint makes it at the first start, in
  `/var/lib/m8r/data/secret`. `M8R_SECRET` in the container's environment takes its place.
- **Limits.** The container's memory limit is the one on m8r's Settings page (Memory limit
  GB), or else 62.5% of the router's memory. m8r writes it to
  `/var/lib/m8r/data/memory_limit_gb`, and the unit reads it before each start of the
  container, so a change takes a restart. The account can write that file: the host takes
  1 to 5 digits from its first line, and for all else the automatic limit. `m8r status`
  shows the limit in force and where it comes from. From 90% of the limit, the kernel holds
  the container back: all in it gets slow, m8r's pages too, for minutes if a process goes on
  taking memory. At the limit, the kernel ends a process in the container, and the router's
  other services go on. That holds while the limit leaves them the memory that they need:
  with a limit near or above the router's memory, the router runs out first. The limit is
  on memory: of the router's swap, the container can take as much again. To see how much
  memory the container took at most since it started:
  `systemctl show m8r -p MemoryPeak`. The container also gets 16384 processes and threads,
  and 2 GiB of `/dev/shm`.
- **The `m8r` command** (`src/usr/bin/m8r`) is for root, and runs itself with `sudo`:
  `m8r shell` (a login shell as the account), `m8r shell root`, `m8r code` (which is
  `m8r task code`), `m8r status`, `m8r logs`, `m8r restart` and `m8r backup`. Any other
  command is `m8r-cli`'s, in the container, as the account: `m8r task tick`, `m8r doctor`.
  The account has an `m8r` command in the container too, so `m8r code` and `m8r-cli`'s
  commands work in a terminal of the pages.
- **The network.** The container is on a bridge of its own, `m8r0`, at `10.51.50.2`, with
  IPv4 only: it reaches nothing over IPv6. For names it asks podman's resolver on the
  bridge, which asks the router's own (dnsmasq first). So a name of the LAN resolves, by its
  full name: `nas.home.arpa`, and not `nas`.
- **nginx** serves `m8r.schmit.net` with a Let's Encrypt certificate, and passes requests to
  the container at `10.51.50.2:5150`. It keeps requests that carry a share link's token out
  of its log, and tells m8r the caller's address (`X-Forwarded-For`). It limits how often one
  address starts a passkey's sign-in or sends a sign-in code. It passes a WebSocket on, and
  it leaves a connection on which m8r says nothing open for a day. The name and its
  certificate are in
  [the site's file](../src/etc/nginx/conf.d/m8r.schmit.net.conf) by themselves: after a
  change of the FQDN on the Settings page, change them there by hand, and add the name to
  public DNS.
- **The firewall** knows the container by its bridge. The rules are in
  [nftables.conf](../src/etc/nftables.conf), and `test/check` proves them:

  | | |
  | :-- | :-- |
  | From the container | Anything that the router routes to: the internet, the LAN, the guest
  networks, the rXg's network, another container's bridge, and the router's own services (its DNS, its sites, SSH) |
  | To the container | Only the router opens a connection to it, as nginx does: any process on
  the router can, and so can a rootless container of the router, which connects through a helper process there. Nothing on the internet, the LAN, a guest network, the rXg's network or another container's bridge does |
  | To the container's address while it's down | Nothing leaves the router, and the request
  fails at once. nginx holds to that with no firewall loaded too: it sends from the bridge's address, which is gone with the bridge |

  The container starts only while the firewall's unit (`nftables.service`) is up. Podman
  turns the router's routing on when it starts a container, and the router routes nothing
  while no firewall is loaded. A restart or a reload of the firewall leaves the container
  alone, and a run in progress with it. While that unit is down, a container that runs goes
  on, and reaches nothing past the router. Podman has rules of its own for the container's
  network, in a table of its own, which a load of `nftables.conf` leaves alone. After
  `nft flush ruleset`, `m8r restart` makes them again.
- **Copies of the database.** `m8r-backup.timer` copies the database each day to
  `/var/lib/m8r/backup`, which the container doesn't get: no agent can change a copy.
  `m8r restart`, which `install` runs, adds a copy before the container starts with a new
  image, and `m8r backup` adds one now. The newest 14 of each kind stay. On the host, only
  root and the container's account read the database and its copies.

## When something is wrong

- The Errors page says what m8r knows is wrong, and since when.
- `m8r status` shows the container's unit and its processes, with the agents of the runs in
  progress and the shells of the terminals among them, and the runs that aren't over.
- `m8r logs` shows what the container printed: the entrypoint, the requests and the ticks. It
  takes journalctl's options: `m8r logs -f`, `m8r logs --since today`.
- `m8r doctor` checks the config and the database.
- `m8r task tick` does now what the scheduler does every minute.
- `m8r task runs` lists the runs that aren't over, and `m8r task output id:12` prints what one
  prints, as it comes. An update of the tools, or a tool's command in a terminal, has a line
  there while it's in progress, with the ID 0.
- `m8r shell` is a shell as the account, to see what an agent sees. `m8r shell root` is one
  as the container's root, to look at the system. What root changes outside `/data` and
  `/home` is gone at the next start.
- **The container doesn't start.** `m8r logs` says why. "m8r starts only while the firewall
  is up": start the firewall, with `sudo systemctl start nftables`, and m8r starts within
  seconds. "/data isn't the account's to write": on the host, `/var/lib/m8r/data` must be uid
  and gid 1001000's, and so must the account's home and all in it. "there's no database": an
  m8r that had a database doesn't start without it, so that it doesn't start with nothing. Go
  back to a copy, as below.
- **The FQDN is wrong,** so m8r's address is a name that nginx doesn't serve. A session from
  before the change still opens Settings at the name that nginx serves: put the FQDN right
  there. With no session, run `m8r code` and type the code on the sign-in page at that name:
  the address that the command prints is the wrong one. With no browser, make a token of
  scope `all` (`m8r task token`), and send `PATCH /api/settings` with the right `fqdn` (see
  [The API and Duet](#the-api-and-duet)). Until the FQDN is right, a passkey doesn't sign in
  and a terminal doesn't connect.
- To stop one task's runs, disable the task. To stop them all, and the pages with them:
  `sudo systemctl stop m8r`. To take back one run that waits, use "Remove" on its page.
- **To go back to a copy of the database,** stop m8r, keep a copy of the database that you
  leave, and put the older copy in its place, as the container's account
  (`sudo ls /var/lib/m8r/backup` lists the copies):

  ```sh
  sudo systemctl stop m8r && m8r backup &&
    sudo setpriv --reuid=1001000 --regid=1001000 --clear-groups sh -c '
      cd /var/lib/m8r && rm -f data/m8r.sqlite.new &&
        cp backup/m8r-update-<time>.sqlite data/m8r.sqlite.new &&
        rm -f data/m8r.sqlite-wal data/m8r.sqlite-shm &&
        mv -T data/m8r.sqlite.new data/m8r.sqlite' &&
    sudo systemctl start m8r
  ```

  Each step needs the one before it. If one fails, the rest don't run, m8r stays stopped,
  and the copy that `m8r backup` made has the database as it was. If the database itself is
  gone, there's nothing to keep: leave `m8r backup &&` out.

  An m8r that's older than the database doesn't start. To go back to an older m8r too,
  check its commit out and run `sudo ./install` in place of `sudo systemctl start m8r`: it
  builds the older image, and starts the container with it. That holds for an m8r that runs
  in the container, and not for the one from before it, which kept its files in other
  places.

## Security

Hyperion is also the home router, and the agents read issues and PRs/MRs that other people
wrote. Expect a prompt injection someday.

What isolates the agents is the container: a filesystem of its own, an account that is no
user of the host, no `sudo`, and a memory limit. The network isolates nothing: the container
reaches the LAN and the router's own services, Redis among them.

- **An agent is the account.** It runs as the same account as m8r, with no questions asked of
  anyone, so it can use every login in that home, change m8r's database, and read its secret.
  m8r adds no sandbox of its own: the limits are the container's, and what the account's
  logins can do elsewhere. Use forge tokens that cover only the repos to maintain, and don't
  put your own SSH key there.
- **The container keeps the account off the box.** The account isn't root in the container,
  and can't become root: there's no `sudo`, and no program gets more rights than the one
  that started it. The container's root is itself an id with no rights on the host, and the
  account is no user there. Of the host's files, the container has its two directories. It
  has the host's kernel, though: a container isn't a virtual machine, and a bug in the
  kernel can open it.
- **The network doesn't keep the account in.** The container opens a connection to
  anything that the router reaches: the internet, every device on the LAN and the guest
  networks, the rXg's network, and the router's own services (SSH, Postgres, Redis, the
  UniFi controller). What it sends to a device comes from the router's own address. So an
  agent that an issue has turned is on your LAN, and only a service's own login keeps it
  out. The router's Redis has none (see [redis.conf](../src/etc/redis/redis.conf)): such an
  agent reads and changes all that is in it, and can fill the router's memory through it.
  The container reaches nothing over IPv6: it has no IPv6 address. Nothing but the router
  opens a connection to the container.
- **The memory limit protects the router from an accident,** and is no boundary against an
  agent. At the limit, the kernel ends a process in the container, and not one of the
  router's, as long as the limit leaves the router the memory that it needs (see
  [On hyperion](#on-hyperion)). So it stops a run that takes too much. It doesn't stop an
  agent that an issue has turned: the agent runs as the account, which writes the settings
  record and the file that the host reads for the next start, and it can end m8r, which
  then starts again.
- **The address is the account's to change too.** A session or a token with scope `all` can
  change the FQDN and the memory limit GB, and such a change restarts m8r. An agent can do
  the same with no token, since it writes the record and the files that a start reads. With
  a wrong FQDN, the passkeys and the links that m8r prints don't work until the name is put
  right.
- **The database has copies that no agent reaches** (see [On hyperion](#on-hyperion)). An
  agent can change the database itself, and the run's reports in it.
- **m8r's SSH key is in its database.** Where m8r manages its account, the settings record
  has the account's key pair, so that a new home gets the same key. Whoever can read the
  database, or a backup of it, has the private key, and so does every agent: it runs as the
  account. Give the key the least rights on each forge. m8r itself shows the private key
  nowhere: no page, API answer, MCP tool, error or log line has it. The settings are for a
  session or a token with scope `all`.
- **A session is the keys.** Whoever holds a live session can change the prompts and the
  tasks' commands, and so run anything as the account. So can a token whose scope has
  `tasks`, or is `all`: a task's command is any command, so such a token is as good as a
  shell as the account. Give
  a token the least that its holder needs, and end a session that you don't know on the
  Passkeys page: the sign-in codes that it made end with it. When you doubt more than one,
  select **Sign out everywhere**, which also ends every sign-in code that's out. Then remove
  each passkey that you don't know, and revoke each connection that you don't know: a
  session can add a passkey and approve a connection, and neither ends with it. A share
  link that it made stays good for its 72 hours, unless you rotate the secret.
- **A session is a row.** The browser's cookie has an id of 256 random bits, under m8r's
  signature, and the table `sessions` has the id's SHA-256 digest. m8r takes a cookie only
  while its row is live: the row says when the session was last used and when it expires. So
  a session that ended opens nothing, from any copy of its cookie, after a restart too. The
  cookie by itself proves nothing: its row decides. That id is in the cookie and nowhere
  else: no page, answer or log line has it.
- **Only a session says who gets in.** The passkeys, the sessions and the sign-in codes are
  for a signed-in browser, from m8r's own pages. No request with a token makes a code, ends a
  session or adds a passkey, a token with scope `all` included. That's no wall against
  whoever runs commands as the account, who can run `m8r task code`: an agent, and the holder
  of a token that opens a terminal (`all`) or writes a task's command (`tasks`). See the
  first point.
  On the Passkeys page, a session that a sign-in code started makes no code until it has a
  passkey, so the page's codes make no chain of 8-hour sessions. That's no wall either: a
  code's session is a session, which adds a passkey and opens a terminal.
- **Anyone can send the three requests that sign someone in:** `POST /passkeys/login/start`,
  `POST /passkeys/login/finish` and `POST /sign_in_codes/use`. Each gives a session only for
  a passkey's answer or a code that's good, and each must come from m8r's own sign-in page:
  another site's page can't make your browser sign in, or use up the tries.
- **A sign-in code is short, so m8r checks few of them.** A code is 8 of 21 letters: one of
  37.8 billion (35 bits). In any 10 minutes, m8r checks 5 wrong codes from one address (an
  IPv4 address, or the /64 of an IPv6 address, which is what one home or one host has) and
  50 wrong codes in all, and refuses the tries after those
  with no check. A right code is no try. So whoever guesses at one code that's out has 1
  chance in 756 million before it expires, and 1 in 76 million when 10 codes are out, which
  is the most. The counts are in m8r's memory. A restart forgets them, and so gives 50 more
  tries at most. A wrong try ends no code. The address is the last one in `X-Forwarded-For`,
  which nginx writes: what a caller puts in that header comes before it, and counts for
  nothing. Only the router reaches the container, so nginx's word is what m8r gets. What
  doesn't come through nginx can say any address: a program on the router, or an agent in
  the container. For those only the 50 hold.
- **A stranger can keep the sign-in codes out.** Whoever sends wrong codes from 10 addresses
  uses up the 50, and can go on for as long as they like. No code gets in while that lasts,
  and a code expires after its 10 minutes. The passkeys work as before, so this stops a
  device with no passkey, and nobody else. The log names each address that a refused code
  came from: block the senders in nginx or the firewall, then make a new code. The limit is
  the price of a code that's short enough to type.
  A flood can't keep a passkey out. Anyone can start a passkey's prompt, and m8r keeps 64
  that wait, each for 5 minutes. One more ends the oldest of them and is taken. So a flood
  ends only a prompt that waited while 64 newer ones came, and whoever was at it selects
  the button again.
- **m8r keeps a code's seal, not the code.** The table `sign_in_codes` has an HMAC-SHA256 of
  each code under m8r's secret: a plain digest of 35 bits can be searched, so a copy of the
  database gives no code without the secret. m8r compares in constant time, and one message
  answers a code that's wrong, spent or expired. Two requests with one code get one session.
  m8r spends a code and starts its session in one transaction, so a code that someone types
  while you select **Sign out everywhere** leaves no session behind.
  A code is in no request's address: one `POST` takes it, in its body. In the address that
  `m8r code` prints, the code is after a `#`, which a browser sends to no server, and m8r's
  page takes it out of the address bar. The log says that a page made a code, and
  that one was used or refused, with the address that sent it: never the code.
- **The log says who got in, and what changed who gets in.** Each of these has a line at
  `info`, which `m8r logs` shows: a sign-in with a passkey or with a code, the end of a
  session, a passkey added or removed, a sign-in code made on the Passkeys page, a
  connection made, revoked or ended by a code or a refresh token that came a second time, a
  terminal opened or closed, and a save of the settings, with the names of the columns
  that changed. A line has the caller's address (`from`), who did it (`by`: a session by
  its row's id, or a token by its name) and the ids of the rows. No line has a code, a
  token, a cookie or a key, and a share link's address is there without its token. `m8r
  code` writes no line, since what it prints goes to whoever runs it: the line of the
  sign-in says that the command made the code.
- **Another site can't use your session.** Its cookie is `SameSite=Lax`, and m8r also refuses
  a change on a session unless the request comes from one of m8r's own pages. It refuses a
  WebSocket the same way. The second rule covers the other hosts of `schmit.net`, which a
  browser counts as the same site, and a page that this host serves at another port or over
  plain HTTP. What such a page loads from m8r is no use of your session either, so it keeps
  no session from its end.
- **m8r takes the browser's word for where a request comes from.** `Sec-Fetch-Site` must say
  `same-origin`, which a browser says only when the page's scheme, host and port are the
  request's. The browser writes that header: no page's script can set or change a header
  whose name starts with `Sec-`. Where a browser sends none, as Chrome does when it opens a
  WebSocket, `Origin` must be m8r's public address to the letter: its scheme, its host and
  its port. Passkeys and OAuth go by the same address, which is `https://` and the FQDN of
  the Settings page. What a request says of its own host is no measure, since nginx passes
  every request to m8r over plain HTTP. A program that isn't a browser can send any header,
  but it has no session's cookie to send with it.
- **A terminal is the whole account.** It's a shell as the account, with every login in its
  home and with m8r's database and secret within reach: all that an agent has, with someone at
  the keys.
  Only a session opens one, or a token of scope `all`. No other token does, a run's own and a
  connection's included, and no share link. What a terminal prints and what you type in it go to
  the pages that show the terminal, and nowhere else: not to m8r's log, at any log level, and
  not to its database. A terminal's page loads no script from another site, and no other page
  can show it in a frame. A terminal's WebSocket ends with what opened it: m8r takes nothing
  from a page whose session has ended or whose token was revoked, and ends its socket within 5
  seconds. The end of a session ends its sockets at once: a sign-out, **End** on the Passkeys
  page, or the removal of its passkey. m8r opens no terminal's socket for its cookie after
  that. An open socket keeps no session alive: only what you type in it is a use.
- **The dotfiles repo is code that runs as the account.** Its `m8r.toml` gives m8r lines for
  the shell, and m8r runs them as the account, with every login in its home: `install` and each
  tool's `install` or `update` at an update, and each tool's `version` and `status` every 10
  minutes. An update runs with nobody there, at the times of the task `update tools`. It
  clones or pulls, keeps the tasks that the new file declares, and runs what it says in the
  same update, and a task's command runs at the task's times: nothing looks at a change between
  your push and its run,
  and m8r checks no signature. So whoever can push to the dotfiles repo has the account. Name a
  repo that only you push to. The address is in the settings, which only a session or a token
  of scope `all` changes. m8r reads the file only from a clone whose `origin` is that address,
  or another address of the same project, and it pulls from `origin` only: a change of the
  setting never makes m8r run the file of the repo that was there before. That's a check of the
  clone's own config and no proof of where its commits came from, and whoever runs as the
  account can change the checkout, as it can change anything in the home. The same callers get
  the Tools page and its buttons. A button runs a command that the file gives, or that m8r
  has for one of its own tools, and nothing that the request says: the request names a tool
  and one of `install`, `update` and `login`. The token form sends a host's name and a token.
  The host is letters, digits, `.`, `-` and `:`, and the tool's `token` command gets it in
  `M8R_HOST`, and the token on stdin: neither is part of a command line. m8r keeps the token
  nowhere.
- **m8r's own tools come from the network.** An update runs the installers of `claude` and
  `codex` as their makers publish them (`curl … | bash`), and takes the newest release of
  `gh` and `glab` from GitHub and GitLab, over HTTPS and with no check of a signature. To
  install one another way, declare a tool of that name in your dotfiles: its `install` is
  then yours.
  **Clone** on the Repos page is a terminal, for the callers that open one. It gives git the
  URL as one word that's no option. The clone that m8r makes by itself has no terminal, and the
  same callers start one: only they add a repo that has no clone, or give a repo a path with
  nothing at it. A token with the scope `repos` adds a repo for a directory that's there, so
  it brings no project's files to the account. The address of such a clone is
  `git@<host>:<path>.git`, from the project's URL: a host and a path of letters, digits, `-`,
  `_` and `.`. git and ssh ask nothing there. ssh takes a new host's key at the first clone,
  as a person who answers yes does, and refuses a host whose key changed. Where m8r doesn't
  manage its account, it runs only `version` and `status`, from a checkout that you cloned.
- **OAuth opens four requests to anyone.** A client has no token when it starts. So anyone
  can read the three documents that say where and how to sign in
  (`/.well-known/oauth-protected-resource`, the same with `/mcp` after it, and
  `/.well-known/oauth-authorization-server`), and ask for tokens (`POST /oauth/token`). None
  of them gives access. The token endpoint gives tokens for a code or a refresh token of
  m8r's own, and for nothing else. No client has a secret, so m8r can check none: a request
  for tokens that brings one gets nothing. m8r has no client registration: it reads a
  client's document, and keeps what the document says, for a signed-in browser only.
- **Only you approve a connection,** on the consent page, in a session. A token can't,
  whatever it covers. Another site's page can't: the rule for a change on a session covers
  the form, and no site shows the page in a frame. The code that your browser takes back
  works once, for a minute, and only with the client, the PKCE challenge (S256), the scope
  and the endpoint that it was made for. A redirect URI must be one of the
  client's own, letter for letter. Only the port can differ, and only on the client's own
  computer (`localhost`, `127.0.0.1`, `[::1]`). m8r reads the client's document anew for each
  consent page, and your answer goes by what that page showed, for a day at most.
- **A client's name is its document's word.** Anyone can serve a document that describes a
  client, under any name. So the consent page shows the host that served the document in
  its headline: the host is what m8r knows, and the name is that host's word. The redirect
  URI's host is who gets the code.
  Someone else can start a request with the same client, Claude's too, and send you its
  address: the page then looks as it does for a request of your own. So approve only what
  you started yourself, a moment ago, as the page says each time. Any program on your
  computer can ask in the name of a client that gets its answer there, and the page says
  that too. When a request is wrong, m8r doesn't send your browser to the client's address
  by itself: the page says what's wrong, and gives you the link.
- **A connection's tokens are short-lived, and m8r keeps only their SHA-256 digests.** An
  access token works for an hour, at the MCP endpoint only. A refresh token gets the next
  pair, one time. A used one that comes back ends the connection, and so does a code that's
  used twice: two parties then hold it, and m8r can't tell which is the client. Each refresh
  token ends with a seal under m8r's secret, so one that was cut short or changed on its way
  ends nothing. A connection ends by itself after 90 days with no refresh, at its next
  refresh when m8r's secret changed, and at once when you revoke it.
- **A stranger chooses the address of a client's document.** m8r reads it only for a
  signed-in browser, and m8r's own check is the only guard. It asks over HTTPS only, and
  takes only a certificate that the public roots sign. It connects only to an address of the
  public internet, the very one that it checked, and follows no redirect. It gives up after
  5 seconds or 5 KiB. That check goes by the address alone: the router's own public address,
  where its other sites are, is the public internet to it. The container reaches the router
  and the LAN, so nothing behind m8r's check stops such a request: m8r starts a TLS
  connection there, and sends its one `GET` if it gets a public authority's certificate for
  the name. A device of the LAN with a public IPv6 address would be the public internet to
  the check too, but the container has no IPv6. Only the signed-in browser sees why a read
  failed. A client with no connection is forgotten a day after m8r last read its document.
- **The watchlist is text from outside.** An agent or Duet can write an item's note, and the
  note goes into the next prompts. A token or a connection for `watchlist_items` can do that
  and no more.
- **So is what a run printed.** An agent wrote it, maybe after it read a hostile issue. Its
  page shows it as markdown, with the HTML in it as text and each picture as a link, so
  nothing in it runs, and the page loads nothing from another site. The one HTML that counts
  is a part that folds, and m8r writes its tags itself: `<details>`, `<details open>` and
  `<summary>`, with nothing of the text in them. Duet reads it too, if its
  connection covers `runs`.
- **Check the run before sharing.** Anyone with the link can read the run's prompt and its
  input, including watchlist notes, as well as the output, attached HTML and hosted links. A
  hosted URL can still work after the m8r link expires.
- **Artifacts come from agents.** Static pages run in a sandbox with a restrictive content
  policy, even when opened directly. Opening a hosted preview contacts the provider from your
  browser. Treat links and preview content as untrusted.
- **The brand's files need no session.** Anyone can read what's in `assets/static/brand`, at
  `/static/brand/<file>`: m8r's icons, its logo and its web manifest. A browser asks for a
  page's icons and manifest with no session, a phone needs them to put m8r on its home
  screen, and the sign-in page shows the logo. They say nothing of what m8r holds. Put
  nothing else in that folder: a test lists what it holds. Every other static file needs a
  session or a token, and `/favicon.ico` only sends a browser to the icon.
- **The site is public.** Keep Loco, WebAuthn, rmcp, rustls and their dependencies current.

Know these too, before you rely on it:

- **The agents decide what to report, and what to keep on the watchlist.** One that removes the
  wrong item loses your note with it. m8r keeps no history of the watchlist.
- **Prompts post and push as you.** m8r has no switch for that: a prompt that says "post"
  posts. Start with prompts that only print their results.
- **Disk and cost.** Clones and worktrees grow on the router's root filesystem, and each run
  is a full agent session. Set the model and the effort in each task's command.
- **Subscription terms.** Check that your plan allows scheduled `claude -p` runs. An
  `ANTHROPIC_API_KEY` in the account's environment works in its place.
- **No sandbox inside the container.** A program there can't make a user namespace, so
  Chrome's own sandbox doesn't start: run a headless browser with `--no-sandbox`. For the
  same reason, an agent can't run a container of its own.
- **A client that misses the answer to a refresh must sign in again.** Its refresh token is
  used up by then, and when the client sends it once more, the connection ends. Approve the
  client again on the consent page.

## Development

Run these commands in `m8r/`. The project builds its own CLI. The `cargo loco`
alias in [.cargo/config.toml](.cargo/config.toml) runs it with `cargo run --`.

```sh
cargo build --locked
cargo run --locked -- start --scheduler   # http://localhost:5150
cargo run --locked -- task code           # a sign-in code, in another terminal
```

Open m8r at `http://localhost:5150`, as it's written here: that's m8r's address in
development, and a passkey and a terminal's page work at no other. `http://127.0.0.1:5150`
is another address to them.

In development a new task's command is `cat`, which prints the prompt back, so a run costs
nothing. For a real agent, write its command on the task, or start with
`M8R_AGENT='claude -p' cargo loco start --scheduler`. For the API and the MCP endpoint,
`cargo loco task token name:me scope:all` prints a token. The database
(`m8r_development.sqlite`) and the data (`data/`) are in this directory, and git ignores them.

The scheduler runs your own tools here: it asks the forges about the watchlist with your `gh`
and `glab` logins. Leave `--scheduler` out to keep it from that.

Leave `M8R_MANAGED` unset here too. With it, m8r takes the account for its own, your SSH key
included (see [Settings](#settings)). To try what it does, give m8r a `HOME` of its own.

Before a change is done:

```sh
cargo fmt --all
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The tests use stand-ins for the agent, `gh` and `glab`, so they need no logins and no network.
Stand-in agents run the commands of `m8r_prompt` against the API on loopback. They need `curl`
7.82 or newer for `--json` and Python 3.9 or newer for `bin/artifact`. The tests of the
settings record need `ssh-keygen` and `id`, and write keys only under `target/`. The passkey
tests use a software authenticator. The OAuth tests sign in with rmcp's own client, and serve
a client's document over TLS on this host, with a certificate that they make. The
terminals' tests start real pseudo-terminals, with a `/bin/sh` under them that reads no
profile and keeps no history. The tests of the tools make a dotfiles repo with `git` in a
directory under `target/`, with shell lines for tools, and some of them start `m8r-cli`
itself, with that directory for its home. New models, controllers and command-line tasks start from
`cargo run --locked -- generate`, which also wires them in. Entity generation calls
`sea-orm-cli` separately. Use the version in `Cargo.lock` and keep the tool local to the
project. Building, running and testing m8r need no separate CLI installation.

- **Loco 1.3** builds one binary, `m8r-cli`. m8r uses its models and migrations (SeaORM), views
  (Tera), tasks, scheduler, JWTs and signed cookies. Loco calls its command-line jobs tasks
  too (`src/tasks/`, `m8r-cli task tick`). They aren't m8r's tasks, which are rows. A run
  happens inside the tick, so there are no background workers.
- **SQLite**, one file: WAL, a busy timeout, and foreign keys on.
- **A migration** runs in one transaction (`use_transaction`), so one that fails changes
  nothing. When it reads a column, it names the table too: a connection of the pool may know an
  older schema, and SQLite takes a bare quoted name that it doesn't know for text.
- **`migration/schema.sql`** is what the migrations make, in one place to read. In development,
  the migrator writes it each time it runs: `cargo loco db migrate` does, and so does a start.
  The schema is always SQLite's, from a new database in memory, so it's the same whatever
  database m8r uses. A test fails when the file is behind the migrations.
- **hron** reads the tasks' times. It refuses what it can't read, and says where it went
  wrong. english-to-cron, which Loco's own scheduler uses, guesses.
- **rmcp**, the Rust SDK of the Model Context Protocol, serves the MCP endpoint. It and hron
  are young: `Cargo.lock` pins the versions that the tests ran with.
- **OAuth** is m8r's own, with no OAuth crate: `controllers/oauth.rs`, and the models
  `oauth_clients` and `connections`. A row of `oauth_clients` is what m8r last read of a
  client's document. The tests are what holds it to the standards, and rmcp's OAuth client
  is one of them.
- **hyper and rustls** read an OAuth client's document (`src/fetch.rs`). axum and sqlx build
  on both, and tokio-rustls joins rustls to tokio. m8r uses them itself, and no HTTP client
  on top of them, so that it connects to the very address that it checked.
- **pulldown-cmark** reads the markdown that a run printed, for its page. Before that's made
  into HTML, m8r makes text of the HTML in it and of the links that aren't web or mail
  addresses, and links of its pictures (see `views::markdown`). Of the HTML, only the tags
  of a part that folds get to the page, and m8r ends each part that the text leaves open, so
  the page's HTML is whole. m8r also makes a link of each
  bare web address, which pulldown-cmark leaves as text, makes each link to a web address
  open in a new window, and puts `footnote-` before a footnote's name, so that it can't be
  the name of something else on the page. In a table, a line breaks between words and never
  inside one, and a table that's too wide for the page that way scrolls sideways.
- **The pages** are Tera templates and plain forms, with no frontend build, and four small
  scripts for errors, run pages and the dialog of "Run", plus a script for passkeys, two for
  Settings (one copies the SSH public key, and one waits for a restart) and one for a
  terminal's page. The dialog is a `<dialog>` that holds a plain form, which is also a page
  of its own (`/tasks/<id>/run`): with no script, "Run" goes there. The run page shows
  what a run prints as it comes. It reads server-sent events, which a browser's
  `EventSource` gets over plain HTTP and connects to again by itself. m8r only sends there,
  so it needs no WebSocket. The markdown is rendered on the server, where the rules that keep
  it harmless are tested: the script puts each step's HTML in its place. A page asks for the
  stylesheet at an address that changes when the stylesheet does, so a browser never uses an
  old one for a new page.
- **The look** is the brand's. Its colors are the palette at the top of
  `assets/static/m8r.css`: each has a value for a light page and for a dark one, and a page
  follows the system's choice. The green and the amber are too light to read on ivory, so
  there they only fill, and a test measures each color of text on each ground (WCAG AA,
  4.5 to 1). The brand's files are in `assets/static/brand`, under the names that the brand
  kit gave them, and `assets/views/brand` has what a page says of them. Show the mark or the
  logo at a width that's a multiple of 38 pixels, so each pixel of the drawing keeps one
  size. A page that stands alone (the sign-in page, each refusal, and
  `assets/static/404.html`) is for someone who may have no session, and so can't get the
  stylesheet: `views::alone` gives it the palette. The file server can't call that, so
  `404.html` holds what it makes. A test fails when the file is behind, and names the file
  to copy over it.
- **A list** is a table. On a screen that's 52rem wide or narrower, each of its rows is a
  card, and one rule of the stylesheet does that for every table: a template adds no class
  for it. A card has no head over it. So give a cell its column's name in `data-label` when
  its value doesn't say what it is (a time, a count, a state): the card shows the name
  before the value. A cell with the class `nowrap` keeps to one line, whatever its length.
  So it's for a value whose length has a limit. A value of any length, such as an error's
  subject, goes in a `span` with the class `one-line`: it keeps to one line while it's
  short, and wraps when it's long, so the table is no wider than the page. A table that's
  no list, such as the consent page's, gives each row a heading (`th scope="row"`) and
  stays a table. So does a table in what a run printed. `tests/views/lists.rs` names each
  table and what its cards name.
- **A terminal** is a pseudo-terminal with the login shell under it (`src/terminals.rs`). The
  pty-process crate opens it and makes it the shell's controlling terminal: std and tokio
  open none, and the second step takes `unsafe` code. A task of the pages' process pumps each
  terminal: what the shell prints goes to a scrollback that's a mebibyte at most, and what
  the pages send goes to the shell. So a terminal is the pages' own, in no table and in no
  worker's queue. `terminals::open` also takes one command for the login shell to run, with a
  name for the pages to show, and `Terminal::exit_status` waits for that command's end. A
  tool's buttons and a repo's "Clone" use that. `terminals::open_own` starts m8r's own
  program in a terminal, with no login shell between: "Update now" runs `m8r task update`
  so (the process is `/opt/m8r/bin/m8r-cli task update`).
- **The dotfiles and the tools** are in `src/dotfiles.rs`: the reader of `m8r.toml` (the
  `toml` crate, which Loco has already), the checkout, what an update runs for a tool
  (`Tool::at_update`), when one is due (`due`), the look that a tick and the Tools page take
  (`look`), and the update itself (`update`), which a person's terminal and a tick both
  call. A row of `tools` has what a tool's commands last said, and the commands stay in the
  file. An update holds two locks in the data directory: `run.lock`, which is the ticks' own,
  so no run starts and the pages refuse a restart, and `update.lock`, so one update runs at a
  time. A tool's `install` or `update` from its button holds `update.lock` too, in the pages'
  process, until its terminal ends, and the pages refuse a restart under that lock as well.
  The lock file's time says since when it's held, which is how a look knows that one holds
  on for long. `update.out` there has what the last update printed. A tick's update has no
  terminal: each command leads a process group of its own, gets 20 minutes and 16 MiB of
  output, and ends with m8r, as a run's command does (`tools::run_line`). The tick has one
  listener for a stop of m8r (`tools::Stop`), from before its update to its last run: a
  listener that starts later never hears of a signal that came before it, so one for each
  command would lose a stop that comes between two. A look takes no lock for long: a row of
  `tools` keeps when its answer was asked for, and takes no answer that was asked for
  earlier, so a slow look never undoes what an update found.
- **A terminal's page** shows the terminal with [xterm.js](https://xtermjs.org) and its fit
  addon, and talks to it over a WebSocket (axum's `ws`): it's typed in, which server-sent
  events can't carry. `assets/static/terminals.js` is the page's own script. The xterm.js
  files are in `assets/static/vendor/xterm`, as their packages on npm have them, with their
  licenses and a README that says which versions they are and how to get others. m8r serves
  them itself, so the page needs no other site, no build step and no Node.
- **A program's question gets one answer.** xterm.js answers by itself what a program asks
  of its terminal, and gives the answer as it gives what someone typed. Each page that shows
  the terminal would answer, and a page that comes back would answer again. So the page's
  script marks each answer with the question's place in the terminal's output, which is the
  same on each page, and m8r takes the first answer to a question (`Terminal::answer`). The
  script has the list of what xterm.js answers: check it against a new xterm.js, as the
  README beside the vendored files says.
- **The log has no terminal in it.** m8r logs nothing of what a terminal prints or takes. The
  WebSocket's crate would, at the `trace` level, through the `log` crate. So `Cargo.toml` caps
  that crate's records at `debug` for the whole binary (`max_level_debug`), and no setting
  brings them back. A test reads the log at every level.
- **A name is the column's.** What a page calls a field is the name of its column, and so is
  what the API and the MCP tools call it: `max_items` is "Max items" on a task's page. To
  rename one, rename them all.

`migration/schema.sql` has the schema itself. In short, what the database holds, beside Loco's
`id`, `created_at` and `updated_at`:

```
repos            path (unique; from the settings' repos_dir, or a whole place),
                 url (blank, or one repo's)

watchlist_items  url (unique), repo → repos ON DELETE RESTRICT,
                 category (issues|pull/merge requests), priority (medium|high|urgent),
                 note, action (blank|triage|review|work), title, checked_at

dashboards       name (unique)

artifacts        name, url or html, unique per owner by name
                 exactly one owner → dashboards or runs ON DELETE CASCADE

passkeys         name, credential_id (unique), credential, last_used_at

tasks            name (unique), category (blank|all|issues|pull/merge requests),
                 action (all|blank|triage|review|work), max_items,
                 when (a list, one to a line, or blank), enabled, command, prompt

task_repos       task → tasks ON DELETE CASCADE,
                 repo → repos ON DELETE RESTRICT            unique(task, repo)

runs             task → tasks ON DELETE SET NULL (optional),
                 repo → repos ON DELETE SET NULL (optional), name, repo (the repo's path),
                 command, status (queued|running|done|failed), input, output, error,
                 started_at, finished_at, prompt (the run's own, or blank)

errors           subject (one open error at most), message,
                 run → runs ON DELETE SET NULL (optional), cleared_at

tokens           name (unique), digest (unique), scope

settings         one row: username, dotfiles_repo, repos_dir, ssh_public_key,
                 ssh_private_key, fqdn, memory_limit_gb (optional; 1 or more),
                 tools_updated_at (optional)

tools            name (unique), version, installed (optional), status,
                 signed_in (optional), error, checked_at (optional)

oauth_clients    client_id (unique: the address of the client's document), client_name,
                 redirect_uris (a list, one to a line)

connections      oauth_client → oauth_clients ON DELETE CASCADE, scope, resource,
                 redirect_uri, code_challenge, code_digest (unique), code_expires_at,
                 access_digest and family_digest (blank, or one connection's),
                 access_expires_at, refresh_digest, refresh_expires_at, last_used_at

sessions         digest (unique), passkey → passkeys ON DELETE CASCADE (optional: none
                 until a sign-in code's session adds one), by_code, last_used_at,
                 expires_at

sign_in_codes    digest (unique), session → sessions ON DELETE CASCADE (optional: none
                 for a code of the command line), expires_at, used_at (optional)
```

## Not built

- **The choice of an existing database in the app.** A new m8r starts with an empty database.
  To use an older one, put it in place from the host (see
  [When something is wrong](#when-something-is-wrong)).
