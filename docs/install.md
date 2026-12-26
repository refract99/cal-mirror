# Install

Exactly **one** instance may run for a hub; two would undo each other's work. Memory use is well under 256 MB.

Before you start, prepare your CalDAV server as described in [Connect calendars](providers.md#baïkal-or-another-caldav-server). In particular, it must not send invitation mail itself.

## Docker Compose

```sh
git clone https://github.com/refract99/cal-mirror && cd cal-mirror/compose
mkdir -p data secrets/cal-mirror && chmod 700 data secrets
```

1. Edit `cal-mirror.yaml`: your time zone and your addresses.
2. Choose the console's password. This reads it without showing it and stores its hash:

   ```sh
   read -rs PW; HASH=$(printf %s "$PW" | docker run -i --rm ghcr.io/refract99/cal-mirror:0.3.0 hash-password); unset PW
   printf "password_hash: '%s'\n" "$HASH" > secrets/cal-mirror/admin.yaml
   ```

3. Write one file per mail account and calendar into `secrets/cal-mirror/`. The names are yours to choose; [Settings](configuration.md#secrets) lists the values.

   ```yaml
   # secrets/cal-mirror/smtp.yaml
   username: you@example.com
   password: "..."
   ```
   ```yaml
   # secrets/cal-mirror/hub.yaml
   url: https://dav.example.com/dav.php/calendars/you/default/
   username: you
   password: "..."
   ```

4. Start it, as the user who owns these directories:

   ```sh
   chmod 600 secrets/cal-mirror/*.yaml
   CM_UID=$(id -u) CM_GID=$(id -g) docker compose up -d
   ```

   With rootless Podman use `CM_UID=0 CM_GID=0`: there, 0 inside the container is you.

Open `http://localhost:8080` and go on with [First steps](#first-steps). To use the console from other machines, put a reverse proxy with https in front and set `public_url` to its address. Browsers refuse the session cookie over plain http, except on `localhost`.

## Kubernetes

`deploy/` is a plain Kustomize directory: a Deployment, a volume, a Service, an Ingress, and a Role that lets the service read and update secrets in its own namespace. Set `public_url`, `timezone` and `identities` in `deploy/cal-mirror.yaml`, and the host and issuer in `deploy/ingress.yaml`. Then:

```sh
kubectl apply -f deploy/namespace.yaml
alias k='kubectl -n cal-mirror'

read -rs PW; printf %s "$PW" | docker run -i --rm ghcr.io/refract99/cal-mirror:0.3.0 hash-password > hash; unset PW
k create secret generic admin --from-file=password_hash=hash; rm hash

# One per identity, one per source. Values from files stay out of the shell history.
k create secret generic smtp-home --from-literal=username=you@example.com --from-file=password=smtp-password
k create secret generic hub --from-literal=url=https://dav.example.com/dav.php/calendars/you/default/ \
  --from-literal=username=you --from-file=password=hub-password

kubectl apply -k deploy
k rollout status deploy/cal-mirror
```

Do not raise `replicas`. If a GitOps tool manages these secrets, exempt those of Google and Microsoft sources: cal-mirror writes each sign-in back to them.

## First steps

In the console:

1. **Sources → Add source → CalDAV**, with the secret `cal-mirror/hub`. The first CalDAV source becomes the hub. **Test connection** shows whether it works.
2. **Rules and access**: the mail server (`host:465`, or `host:587` for STARTTLS), the address for alerts, and your category rules.
3. **Add source → Google Calendar**, then **Sign in**, choose the calendar and **Save**. The first Google source is the one that receives holds and whose bookings are copied back. Nothing is read or written before you save.
4. Any further calendars, and a token for each script or agent that uses the [API](api.md).
