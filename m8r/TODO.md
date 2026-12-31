# m8r TODO

Anyone should be able to run m8r with their own development environment.
Use my setup on Hyperion as the first example.

## Next

- [ ] **Try it from a real phone, against a real forge.** Start a session from
      Home and a task's run, lose signal, and come back for the answer, the
      report, and the artifacts. Do this while traveling before deciding whether
      to build an app.
- [ ] **Try opencode as an agent.** m8r writes its command line from the tool's
      documentation, and nothing has run it yet. Add other tools as agents when
      I need them.

## Later

- [ ] **Tasks that aren't an agent's.** A task that runs a command of any kind,
      in a table of its own. It has no agent, no git items, and no prompt, so it
      shares little with an agent task.
- [ ] **Prune old sessions and runs.** m8r keeps every one for now.

## Design questions, as decided

### What should persist?

The whole app lives in one long-running container. Two directories of the host
survive a new image: the data (the database, with the sessions, the run history,
and the SSH identity) and the home (tool logins, clones, and unfinished work).
