# m8r TODO

Make m8r work well for my own development environment first. Keep it easy to try
someone else's dotfiles without committing to support every setup.

## Improvements

- [ ] **Start a one-off task from my phone.** On [m8r.schmit.net](https://m8r.schmit.net),
      pick a repo, describe the task, and start a run without creating a schedule.
      I should be able to put my phone away and come back to the output, report,
      and artifacts. Start with the mobile website. Consider an app if the website
      falls short while traveling.
- [ ] **Make the dotfiles repo configurable.** Let me choose which repo sets up
      the environment. Keep it separate from the repos m8r maintains. Make changes
      on my workstation and have m8r pull them.
- [ ] **Run development tools in a container under a chosen Unix username.**
      For my setup, use `gns` so that `$USER`, `$HOME`, the login shell, and file
      ownership agree. Isolate agent work from the host. Use the same environment
      for setup, scheduled runs, and one-off tasks.
- [ ] **Set up SSH on first use.** Generate a dedicated key pair if one doesn't
      exist. Show the public key so I can register it with the forge before
      cloning a private dotfiles repo. Keep the same identity across upgrades.
- [ ] **Set up tools in the browser.** Show which tools are installed and which
      need a login. Open a terminal in the development environment so I can run
      each tool's own setup and sign-in commands. Let me check the result there.

## Open decisions

### What should persist?

Should the whole app live in a long-running container, or should only the tools
and agents run there? Either way, decide what survives replacement. Test an
upgrade with an existing home directory, SSH identity, tool logins, clones, and
unfinished work. Keep m8r's database and run history through the same upgrade.

### Where should settings live?

Consider bringing back a single configuration record for settings I can edit
in the UI, such as the dotfiles repo and username. Which values must be known
before m8r starts? Keep those in deployment configuration. Decide how a username
change should affect an existing home directory.

### How much should m8r know about each tool?

Would an optional `m8r.yml` in the dotfiles repo help? It could list tools,
how to check them, and how to sign in. Try that with an agent CLI and a forge
CLI before building dedicated setup screens. Decide whether the terminal
should be available only during setup.

### Who else should be able to use this?

My `AGENTS.md` assumes clones live under `~/git`. Today m8r stores an explicit
path for each repo. Should m8r adopt my conventions, offer them as defaults, or
leave them entirely to dotfiles?

Try a second dotfiles repo and note what needs to change. Use that experience
to decide whether to keep m8r tailored to my workflow or support other people
running their own installations.
