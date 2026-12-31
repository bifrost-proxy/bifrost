# Enable managed Bifrost upgrades

This optional Linux integration keeps the installation root-owned. It gives the Bifrost service account and authorized WebUI operators permission to request the latest official stable release and restart **bifrost.service**. Restrict administrative access accordingly. A restart briefly disconnects clients.

## One-time setup by the installation owner

- Use a systemd host with Python 3.10+ at `/usr/bin/python3`, glibc on x86-64 or ARM64, and outbound HTTPS access to GitHub API and release assets.
- First deploy a release containing the managed client through your existing deployment process. Older binaries cannot use the socket. Use this script from the same reviewed checkout.
- Run a single foreground service with a static non-root `User=` and one direct `ExecStart=/opt/bifrost/releases/vX.Y.Z/bifrost start ...` in `/etc/systemd/system/bifrost.service`. The version must match. Keep the unit, releases, binaries and their ancestors owned by root and unwritable by other users. Avoid ExecStart overrides and wrappers.
- The service account must own its actual persistent data directory. The system API must be accessible from loopback on the admin port. Use the actual values below. Avoid private temporary directories and keep backups of configuration and data.

```sh
sudo /usr/bin/python3 -I scripts/systemd/managed_upgrade.py install \
  --data-dir /var/lib/bifrost --port 28462
systemctl is-active bifrost-upgrade.socket
```

Setup saves the original unit in `/opt/bifrost/bifrost.service.before-managed`, changes only its executable path, and activates the socket without restarting Bifrost. An existing `/usr/local/bin/bifrost` symlink pointing at the registered binary follows the new entry point. Other installations stay separate. Conflicting files or a repeat install are rejected.

## Update

Click the version in the WebUI status bar, then **Update now**. Alternatively, as the service user, run one command.

```sh
/opt/bifrost/current/bifrost upgrade
```

`update` is an alias. Only the latest stable GitHub release for this architecture is eligible. Local assets, mirrors and version overrides cannot select a privileged payload. If a newer release appeared since opening the dialog, check again. Wait for completion before retrying. The service user cannot change units or write the executable through this interface.

## Recovery and removal

The updater verifies the GitHub asset digest before activation, checks service health after restart and switches back on startup failure. It keeps previous releases. It cannot reverse data migrations or recover automatically from power loss during the switch. Check the active binary and logs before removing any old release.

```sh
readlink -f /opt/bifrost/current
systemctl status bifrost.service bifrost-upgrade.socket
sudo journalctl -u 'bifrost-upgrade@*' -u bifrost.service -n 80
```

For manual recovery, stop accepting requests with `sudo systemctl disable --now bifrost-upgrade.socket`, wait for running upgrade handlers to finish, then point current to a known good retained release and restart only bifrost.service. Verify the version, data and connectivity. Re-enable the socket after recovery.

To undo setup, disable the socket and wait as above. Restore the saved unit if its original release and arguments are still appropriate, otherwise edit the executable path to the desired retained binary. Repoint any CLI symlink following current, remove the two updater units from /etc/systemd/system, run `sudo systemctl daemon-reload` and restart bifrost.service. After verification remove the managed-upgrade.json marker, managed_upgrade.py and current symlink under /opt/bifrost. Keep the backup until recovery is confirmed.
