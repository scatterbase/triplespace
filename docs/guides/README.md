# User guides

Step-by-step guides for running Triplespace: what to type, in what order, and what to check.
They describe how to use what is built; the design behind each step is in the
[architecture chapters](../architecture/README.md), linked from each guide.

| Guide | For |
|---|---|
| [Quickstart](quickstart.md) | Building Triplespace, creating an instance and its first wiki, and starting the server; then adding wikis, adopting an existing Wikibase, mirroring a remote one, bots and tools, and deploying behind a proxy. |
| [Hosting several wikis](hosting-several-wikis.md) | Deploying an instance that serves several wikis in production: host names, DNS, TLS and the reverse proxy, the server's settings, creating the wikis, and what this version does not support yet. |
| [Moving an instance](moving-an-instance.md) | Taking an instance, with every wiki, its history, accounts and keys, from one Triplespace installation to another: a new server, a new database. |
| [Updating automatically](updating-automatically.md) | Keeping an instance on the newest commit on `main` that has passed CI: a systemd timer that builds it, migrates the database, checks the site and rolls back the binaries and the database if either step fails. |

Using a Wikibase client library against Triplespace is covered in
[Client libraries](../clients.md).
