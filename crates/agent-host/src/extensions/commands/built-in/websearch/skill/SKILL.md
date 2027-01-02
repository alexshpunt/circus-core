---
name: websearch
description: "Search the web and pictures, and see which service does it"
---

# Search the web

```sh
circus websearch --help                          # all that it can do
circus search-services show                      # the services, and which one is in use
```

- `circus websearch <args>` searches the web and pictures.
- `circus search-services use <service>` chooses the service. Change it only when your user asks.
- `circus search-services credit` shows what is left at the services.
- `circus search-services connect <service>` and `circus search-services forget <service>` save and delete a key. Your user does
  this in the settings. Never ask your user for a key in a chat.

## Files

- `{circus}/websearch.json`: the choice of the service. Change it with `circus search-services use <service>`.
- `{circus}/websearch-keys.json`: the keys. Do not read or change it.
