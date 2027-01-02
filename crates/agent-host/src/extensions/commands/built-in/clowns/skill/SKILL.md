---
name: clowns
description: "Permanent agents of your user, each with a name, a chat and a home of its own. Make one only if your user asks"
---

# Clowns

A clown is a permanent agent of your user. It has a name, a chat and a home folder of its own, and it stays when its work is
done. It works in the folder of its project. It can have routines, see `circus --skill routines`. A clown is no helper: for one task, start a helper.

- `circus clowns new <name> <task>` makes a clown that is bound to your project. Use it only if your user asks for one. The task
  says what it is for, in the words of your user.
- `circus clowns icon <file>` gives you an icon of your own, if you are a clown.

Your user makes, renames and deletes clowns in the sidebar.

## Files

- `{circus}/clowns/<name>`: the home of a clown. `AGENTS.md` in it has its name and its task. The clown can change it, and keeps
  its own files there.
- `{agents}/work.sqlite`: the list of the clowns.
