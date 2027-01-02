---
name: instructions
description: "Read and change what your user tells all agents, or the agents of one project"
---

# The instructions of your user

Your user can give instructions to all agents, and more of them to those of one project. You have them already. When your user
wants a rule for the agents of your project or of all projects, change them here:

```sh
circus instructions show                         # the texts with their versions
circus instructions edit --version 1798650000000000 --old "Use tabs." --new "Use spaces."
circus instructions edit --global --version 0 --text "Answer in short sentences."
```

- A change counts at once for all these agents, and it needs the `version` that you read.
- Change only what your user wants. Your user sees the change in your chat and can undo it.
- A file such as `AGENTS.md` belongs to the repository, and its rules are for everybody who works there.
- `circus instructions clear` removes a text, `circus instructions undo` takes the last change back, and
  `circus instructions history` tells who changed it.
- If you work on another machine than your user, the instructions of your project come from the computer of your user. You can
  read them, but only the user can change them there, so tell your user what you want to change.

## Files

- `{settings}`, key `instructions`: the text for all agents.
- `{agents}/work.sqlite`: the texts of the projects. Change both only with the commands.
