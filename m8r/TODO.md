# m8r TODO

Anyone should be able to run m8r with their own development environment.
Use my setup on Hyperion as the first example.

## First — dispatch a run from my phone

- [x] On [m8r.schmit.net](https://m8r.schmit.net), pick a repo, say what to do,
      and start a one-off run. A task with a blank `when` runs only when asked,
      and "Run" asks for the run's own prompt. So one such task for the repos
      that I dispatch to takes the place of a form with no task.
- [x] Confirm when m8r accepts the run. I can then close the browser or lose
      signal and come back to the same run for its output, report, and artifacts.

Try the mobile website while traveling before deciding whether to build an app.

## Next — let each developer declare their environment

- [x] **Declare the environment for each installation.** Specify the Unix
      username, dotfiles repo, and default directory for clones. My setup uses
      `gns` and `~/git`. Keep explicit paths for repos that live elsewhere.
- [x] **Run agents and tools in a container.** Use the declared account for
      setup, scheduled runs, and one-off runs. Make sure `$USER`, `$HOME`,
      the login shell, and file ownership agree.
- [x] **Set up SSH on first use.** Generate a dedicated key pair if one doesn't
      exist. Show the public key so the developer can register it with the forge
      before cloning private dotfiles. Keep the same identity across upgrades.
- [x] **Pull dotfiles from the configured repo.** Keep it separate from the
      repos m8r maintains. Developers make and push changes from their own
      workstations. m8r only pulls.
- [x] **Provide a browser terminal inside the container.** Open a shell as the
      same user that runs tasks, with the same home directory and tools. Show
      which tools need setup or a login so the developer can run each tool's
      own commands and verify the result in that shell.
- [x] **Test a second installation.** Use a different dotfiles repo, the user
      `dev`, and clones under `~/src`. From the browser terminal, verify the
      setup, then dispatch a run from a phone. It should work without editing
      m8r's source. Tested in a VM, with a browser at a phone's width.
- [ ] Do the same from a real phone, against a real forge.

## Later — pick a task's agent

- [ ] **Select the agent tool of a task,** in place of typing the whole
      command with its arguments. The choices are the `tools` that the dotfiles
      repo's `m8r.toml` lists, and m8r knows the command line of each. A full
      command that I type myself must still work.

## Design questions, as decided

### What should persist?

The whole app lives in one long-running container. Two directories of the host
survive a new image: the data (the database, with the run history and the SSH
identity) and the home (tool logins, clones, and unfinished work).

### Where should the environment be declared?

In one database record, on the Settings page: the username, the FQDN, the
memory limit, and the dotfiles repo. The dotfiles repo's `m8r.toml` says the
directory for clones. Deployment
configuration keeps the first start's username and FQDN, the agent's command,
and extra Debian packages. A username change restarts m8r, moves the home, and
leaves a link at the old path.

### How much should m8r know about each tool?

Nothing. The dotfiles repo sees to its tools itself. Its `m8r.toml` names four
commands: the ones that install the environment, update it, sign the tools in,
and check that they're signed in. m8r runs the install after a clone and the
update before runs start, and the Tools page runs each in a terminal. The file
also lists the tools that an agent can be.
