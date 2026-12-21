# Politique de marques et de non-affiliation — OVPT Unleash (`COMP-008`)

Ce document précise le régime juridique applicable au nom, aux marques et à l'identité visuelle du projet **OVPT Unleash**, en complément de la licence [`LICENSE`](../LICENSE) (**Apache License 2.0**) et des notices [`NOTICE`](../NOTICE).

## 1. Portée de la licence Apache-2.0 (Section 6 — Trademarks)

Le code source et la documentation du dépôt **OVPT Unleash** sont distribués sous licence **Apache-2.0**. Conformément à la **section 6 de la licence Apache-2.0**, cette licence **ne concède aucun droit** sur les noms commerciaux, marques, logos ou signes distinctifs **« OVPT »** et **« OVPT Unleash »**, hormis l'usage factuel et raisonnable requis pour décrire l'origine du logiciel et reproduire le contenu du fichier `NOTICE`.

## 2. Non-affiliation expresse (homonymie open source)

**OVPT Unleash** est un orchestrateur local d'agents et de workflows développé dans le cadre de l'écosystème **OVPT**.

**OVPT Unleash n'est ni affilié, ni sponsorisé, ni approuvé par Unleash AS (`getunleash.io`), éditeur de la plateforme de feature flags « Unleash ».** Les deux projets sont entièrement distincts par leur auteur, leur architecture, leur domaine fonctionnel et leur distribution. Toute référence au nom de ce dépôt doit conserver le préfixe **« OVPT Unleash »** dans la communication publique afin d'écarter tout risque de confusion auprès des utilisateurs.

## 3. Règles applicables aux forks et distributions dérivées

Tout fork ou distribution dérivée redistribuée publiquement :

1. doit conserver les mentions de copyright, le fichier `LICENSE`, le fichier `NOTICE` et l'inventaire `THIRD-PARTY-LICENSES` conformément à la licence Apache-2.0 ;
2. doit adopter un nom de produit et des identifiants de paquets distincts ne laissant pas croire à une distribution officielle **OVPT Unleash** ;
3. ne doit pas réutiliser les logos ou marques « OVPT » pour qualifier une version modifiée sans accord écrit préalable.

## 4. Statut de la vérification juridique d'antériorité (`EXT-OSS` / `COMP-008`)

- **Gate conformité V1 (`COMP-008`)** : la cohérence entre [`LICENSE`](../LICENSE) (Apache-2.0 verbatim), [`NOTICE`](../NOTICE), [`deny.toml`](../deny.toml) (zéro dépendance copyleft forte, exceptions datées avec `expiry`), `THIRD-PARTY-LICENSES`, le SBOM CycloneDX 1.5 (`qualification/packaging/sbom.cdx.json`) et la présente note de marque / non-affiliation est vérifiée en continu par la CI.
- **Vérification d'antériorité de marque (INPI / EUIPO / USPTO, `EXT-OSS`)** : l'enregistrement ou le dépôt officiel de la marque **« OVPT Unleash »** (distincte de la marque « Unleash » en classe 9/42 détenue par des tiers) relève d'une revue juridique humaine préalable à toute commercialisation ou diffusion grand public sous marque déposée. En attendant cette validation formelle, le projet est diffusé sous l'appellation qualifiée **« OVPT Unleash »** accompagnée de la clause de non-affiliation ci-dessus.
