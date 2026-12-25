# SSH groups

In the SSH sidebar, expand **Groups** and choose **New group**. Give it a name, select saved servers, and choose whether agent access should be enabled when the group opens. When agent access is enabled, select the agent name, access mode, expiry, and passphrase rotation. Save the group, then select it in the sidebar to open a new group session. The saved group button displays its agent access mode.

Each launch creates its own set of SSH tabs. The upper tab row contains manual tabs and group sessions; select a group to see its overview and server tabs in the second row. The overview shows connection status and errors for each server. An encrypted key may require a passphrase. Other servers can continue opening while a prompt is displayed. Failed servers can be retried from the overview.

When a server's run connection is ready, its agent grant is enabled using the group's settings. The overview can show the current per-tab passphrases or copy all available tab names and passphrases. A rotating passphrase changes after a command, so use the latest one. Full mode permits the agent to run commands without per-command approval. Opening a group with Full displayed enables that access for its successfully connected tabs.

**Disconnect group** closes only that group session's tabs and revokes their grants. Manually opened tabs and other group sessions remain open, including those connected to the same server. Saved groups remain available after disconnecting; their definitions do not store agent passphrases, and active grants are not restored when the app restarts.
