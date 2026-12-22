# proton-bridge

Proton Mail Bridge on a headless server, in Docker, built from Proton's own release package (checksum pinned).
IMAP on 1143 and SMTP on 1025, on 127.0.0.1 and one private address you choose, such as the server's Tailscale IP.
Needs a paid Proton plan.

```sh
echo BIND_ADDRESS=100.x.y.z > .env
docker compose build
./login        # sign in; saves mail-app settings to account-info
```

- Mail apps: STARTTLS, with the username and password from `account-info` (Bridge's own password, not Proton's).
  The certificate is Bridge's own, made for 127.0.0.1, so apps ask you to trust it once.
- The `data` volume holds the signed-in account and the key that unlocks it. Anyone who can read it can read the mail.
- Update: change `BRIDGE_VERSION` and `BRIDGE_SHA256` in `Dockerfile` and the image tag in `compose.yml`, then
  `docker compose up -d --build`. Bridge can't update itself here.
- Remove: `docker compose down -v --rmi all`. This also signs the account out of this machine.
