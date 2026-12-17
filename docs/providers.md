# Fournisseurs de modèles IA (`ADR-28`) & gestion des secrets

Unleash intègre **20 presets natifs** écrits sans SDK tiers encombrants (`reqwest` + `rustls`), avec séparation stricte entre profils locaux (`local_only` sans fuite cloud) et fournisseurs distants (`approved_remote`). Aucun secret n'est jamais stocké dans les fichiers JSON, SQLite ou les journaux (`INV-052`).

## Consulter le catalogue intégré

```sh
unleash provider presets
```

## 1. Fournisseurs Cloud natifs

| Fournisseur | `provider_kind` | `dialect.kind` | Modèles courants | Authentification |
| --- | --- | --- | --- | --- |
| **OpenAI** | `openai` | `openai_responses` | `gpt-6.1-sol`, `gpt-6-luna`, `gpt-5.4`, `gpt-5-mini` | Bearer via `os-secret:...` |
| **Anthropic** | `anthropic` | `anthropic_messages` | `claude-fable-5-2`, `claude-sonnet-5-0`, `claude-haiku-5-5` | `x-api-key` via `os-secret:...` |
| **Google Gemini (natif)** | `google_gemini` | `google_gemini_native` | `gemini-neon`, `gemini-carbon`, `gemini-2.5-pro`, `gemini-2.5-flash` | En-tête `x-goog-api-key` (jamais `?key=` en URL) |
| **Google Vertex AI** | `google_vertex` | `google_gemini_native` | `gemini-neon`, `gemini-carbon`, `gemini-2.5-*` | Jeton OAuth / secret ref |
| **Mistral / OpenRouter** | `mistral` / `openrouter` | `openai_chat_completions` | `mistral-large-latest`, etc. | Bearer via `os-secret:...` |

> [!IMPORTANT]
> Pour **Google Gemini**, l'endpoint canonique est `https://generativelanguage.googleapis.com` sans suffixe `?key=`. Unleash transmet automatiquement la clé issue du coffre OS dans l'en-tête HTTP `x-goog-api-key`.

## 2. Moteurs locaux sur loopback (`local_only`)

Aucune clé API requise (`auth: { "kind": "none" }`, `locality: "local_only"`, `placement_class: "local_loopback"`). Aucun repli cloud implicite n'est possible :

| Moteur | `provider_kind` | `dialect.kind` | Endpoint par défaut |
| --- | --- | --- | --- |
| **Ollama** | `ollama` | `ollama_chat` | `http://127.0.0.1:11434` |
| **LM Studio** | `lmstudio` | `openai_chat_completions` | `http://127.0.0.1:1234/v1` |
| **`llama.cpp`** | `llama_cpp` | `openai_chat_completions` | `http://127.0.0.1:8080/v1` |
| **Apple Silicon MLX (`mlx_lm.server`)** | `mlx` | `openai_chat_completions` | `http://127.0.0.1:8080/v1` |
| **Ramalama / LocalAI / Jan** | `ramalama` / `localai` / `jan` | `openai_chat_completions` | `127.0.0.1:8080` ou `:1337` |

## 3. Serveurs privés & auto-hébergés (vLLM, SGLang, TGI, LiteLLM, mTLS)

Pour un cluster interne (`placement_class: "self_hosted_private"`), vous pouvez spécifier :
- **`tls`** : `ca_cert_file` (CA privée PEM), `client_cert_file` et `client_key_file` (mTLS mutuel, permissions `0400`/`0600`) ;
- **`auth: { "kind": "none" }`** : autorisé sur `self_hosted_private` (y compris pour l'inventaire `/v1/models`, la sonde de génération distante et les conversations streaming lorsque l'authentification repose sur mTLS ou un réseau interne confiné ; refusé fail-closed sur `external_cloud`) ;
- **`enable_thinking`** *(booléen optionnel, omis par défaut)* : transmet `chat_template_kwargs: {"enable_thinking": false|true}` à l'exécution sur les profils `approved_remote` (`self_hosted_private`) en dialecte `openai_chat_completions` (`llama.cpp`, vLLM, `SGLang`, ex. `NVIDIA-Nemotron-3.5-Bolt-E2B-2GB` pour éviter d'épuiser `max_tokens` dans `reasoning_content` ; le chemin `local_only` actuel reste réservé à `ollama_chat`). Refusé fail-closed sur tout profil `external_cloud` et sur tout autre dialecte ;
- **`extra_headers`** : table clé/valeur non secrète (`BTreeMap<String, String>`), ex. `{"X-Tenant-Boundary": "internal-private"}` ; tout en-tête d'authentification brut y est refusé fail-closed.
- **Vérification réseau (`OPUS-191`)** : `self_hosted_private` exige que les adresses résolues ou littérales appartiennent à un réseau privé (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10` CGNAT ou `fc00::/7` ULA, hors IMDS) ; une adresse IPv6 globale (`2000::/3`) est refusée. Les fournisseurs cloud publics (`openai`, `anthropic`, `google_gemini`, `google_vertex`, `openrouter`, `mistral`) ne peuvent pas déclarer `self_hosted_private`. Un profil `openai_compatible`, `anthropic_compatible` ou `litellm` visant une API publique **doit** déclarer `"placement_class": "external_cloud"`, sinon la classe par défaut `self_hosted_private` fait échouer sonde et conversation. `external_cloud` n'impose aucune classe d'adresse afin de rester compatible avec PrivateLink / Private Endpoint.

Exemple de définition prête à l'emploi : [`examples/06-providers-configuration/self-hosted-mtls.json`](../examples/06-providers-configuration/self-hosted-mtls.json).

## 4. Enregistrer & valider tous les profils

```sh
make example-06-providers
```

Ou manuellement avec la CLI :

```sh
unleash provider set --profile-id <UUID> --file examples/06-providers-configuration/local-ollama.json --expected-revision 0
unleash provider list
```

## 5. Règle d'or sécurité & trousseau (`INV-052`)

- **macOS** : `unleashd` lit les références `os-secret:...` depuis le trousseau natif (`/usr/bin/security`).
- **Linux** : `unleashd` utilise `Secret Service` (`secret-tool` / `DBUS_SESSION_BUS_ADDRESS`), ou en environnement serveur conteneurisé la référence configurée côté coffre/relais.
- Ne mettez jamais de clé `sk-...` dans une définition JSON, un variable d'environnement non protégée ou un dépôt Git : `SetProviderProfile` et `SetSecretReference` rejettent immédiatement tout secret brut détecté.

![Parc de fournisseurs et suivi de budget](assets/providers-fleet-budget.png)
