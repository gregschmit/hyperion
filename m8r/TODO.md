# m8r TODO

Anyone should be able to run m8r with their own development environment.
Use my setup on Hyperion as the first example.

## First — dispatch a task from my phone

Build this with the existing runner before starting the container work.

- [ ] On [m8r.schmit.net](https://m8r.schmit.net), pick a repo, describe a task,
      and start a one-off run without creating a schedule.
- [ ] Confirm when m8r accepts the task. I can then close the browser or lose
      signal and come back to the same run for its output, report, and artifacts.

Try the mobile website while traveling before deciding whether to build an app.

## Next — let each developer declare their environment

- [ ] **Declare the environment for each installation.** Specify the Unix
      username, dotfiles repo, and default directory for clones. My setup uses
      `gns` and `~/git`. Keep explicit paths for repos that live elsewhere.
- [ ] **Run agents and tools in a container.** Use the declared account for
      setup, scheduled runs, and one-off tasks. Make sure `$USER`, `$HOME`,
      the login shell, and file ownership agree.
- [ ] **Set up SSH on first use.** Generate a dedicated key pair if one doesn't
      exist. Show the public key so the developer can register it with the forge
      before cloning private dotfiles. Keep the same identity across upgrades.
- [ ] **Pull dotfiles from the configured repo.** Keep it separate from the
      repos m8r maintains. Developers make and push changes from their own
      workstations. m8r only pulls.
- [ ] **Provide a browser terminal inside the container.** Open a shell as the
      same user that runs tasks, with the same home directory and tools. Show
      which tools need setup or a login so the developer can run each tool's
      own commands and verify the result in that shell.
- [ ] **Test a second installation.** Use a different dotfiles repo, the user
      `dev`, and clones under `~/src`. From the browser terminal, verify the
      setup, then dispatch a task from a phone. It should work without editing
      m8r's source.

## Open design questions

### What should persist?

Should the whole app live in a long-running container, or should only the tools
and agents run there? Either way, decide what survives replacement. Test an
upgrade with an existing home directory, SSH identity, tool logins, clones, and
unfinished work. Keep m8r's database and run history through the same upgrade.

### Where should the environment be declared?

Which settings must be available before m8r starts? Keep those in deployment
configuration. Consider a single database record for settings the developer
can edit in the UI. Decide how a username change affects an existing home
directory.

### How much should m8r know about each tool?

Would an optional `m8r.yml` in the dotfiles repo help? It could list tools,
how to check them, and how to sign in. Try that with an agent CLI and a forge
CLI before building dedicated setup screens.
