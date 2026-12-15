# Dépannage rapide (FAQ)

## 1. Port déjà utilisé (`7432` ou `17433`)

**Symptôme** : `make quickstart` ou `make up` signale que `127.0.0.1:7432` est déjà occupé.

**Solution** : inspectez le processus ou changez simplement de port :
```sh
lsof -nP -iTCP:7432 -sTCP:LISTEN
make quickstart WEB_PORT=7442
# Ou pour Docker Compose autonome :
make up-web-docker DOCKER_WEB_PORT=17443
```

## 2. Linux : erreur sur `/run/user/<uid>/unleash` absent (`REQ-CORE-001`)

**Symptôme** : en environnement headless, conteneur ou CI Linux sans session `systemd --user`, `unleashd` refuse de démarrer sur le rendez-vous canonique `/run/user/<uid>/unleash`.

**Solution** : passez explicitement un répertoire privé en mode `0700` via `--rendezvous-dir`. Les cibles du [`Makefile`](../Makefile) (`make quickstart`, `make up`, `make seed`) créent automatiquement `$(DATA_ROOT)/runtime/rdv` en `chmod 0700`.

## 3. Partage réseau SMB & caches Rust / `node_modules`

**Symptôme** : compilation lente ou permissions instables lorsque le dépôt est monté sur un partage SMB.

**Solution** :
- Conservez `git config core.fileMode false`.
- Si [`tools/bench/env.sh`](../tools/bench/env.sh) est présent sur votre poste, les scripts `tools/make/*.sh` le chargent automatiquement afin de déporter `CARGO_TARGET_DIR`, `PNPM_STORE_DIR` et le répertoire de build frontend sur disque SSD local plutôt que sur le montage SMB.

## 4. `node` / `pnpm` ou toolchain Rust `1.94.1` manquants

```sh
make doctor   # Affiche la commande exacte d'installation pour chaque prérequis absent
```
- Rust : `rustup toolchain install 1.94.1` (voir [`rust-toolchain.toml`](../rust-toolchain.toml)).
- Node / pnpm : Node >= 20 + `corepack enable && corepack prepare pnpm@latest --activate`.

## 5. Clés API & trousseau OS (`SetProviderProfile` / `SetSecretReference`)

- Unleash refuse tout secret brut (`sk-...`, `?key=`, mot de passe en clair) dans les JSON de profils ou les logs.
- Si vous testez `make demo` ou `make example-06-providers` avec `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` ou `GOOGLE_API_KEY` en RAM, les scripts utilisent le trousseau natif (`/usr/bin/security -i` sous macOS, `secret-tool` avec `DBUS_SESSION_BUS_ADDRESS` sous Linux) de façon éphémère puis suppriment l'entrée dans un bloc `finally`.
- Sous Linux headless sans D-Bus `secret-tool`, utilisez les profils locaux sans clé (`local_only`) ou exécutez `--check` pour valider les configurations.

## 6. Réseau `ovtp-identity` absent lors de `make up-oidc`

**Symptôme** : `make up-oidc` indique que le réseau Docker `ovtp-identity` n'existe pas.

**Solution** : utilisez le mode autonome sans Keycloak (`make up` ou `make up-web-docker`), ou démarrez au préalable la pile Keycloak dans `OVTP_OPS_DIR` avant de relancer `make up-oidc`.

## 7. Remise à zéro complète sans risque (`make reset CONFIRM=1`)

Si votre base locale `$(DATA_ROOT)` est corrompue ou si vous souhaitez repartir d'un état vierge :
```sh
make reset CONFIRM=1
make quickstart
```
`make reset` requiert `CONFIRM=1`, vérifie que `DATA_ROOT` ne pointe ni sur `/`, ni sur `$HOME`, ni sur le dépôt, arrête les processus locaux puis supprime uniquement `$(DATA_ROOT)` et les volumes Docker `unleash-local` (jamais `ovtp_ops_pg_data` ni aucun autre service).

## Lien de lancement requis (`auth_mode = none` local)

En mode local loopback (`make up` / `make quickstart` / `unleash web serve --auth-mode none`), ouvrir `http://127.0.0.1:7432/` sans cookie ni fragment affiche *Lien de lancement requis* : c’est la protection anti-élévation inter-UID (`OPUS-024`). Ouvrez le lien complet `http://127.0.0.1:7432/#unleash_launch=…` affiché au démarrage ou lisez le jeton `0600` dans `$(DATA_ROOT)/runtime/unleash-web.launch-token`. Une fois la session ouverte, le cookie suffit pour les rechargements de page.
