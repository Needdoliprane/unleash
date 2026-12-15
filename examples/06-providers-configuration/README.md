# Exemple 06 — Configuration des fournisseurs de modèles IA (ADR-28)

## Objectif

Configurer et valider l'ensemble des profils fournisseurs pris en charge par Unleash (sans aucun secret en clair dans les fichiers JSON) :

- **Cloud natif** : OpenAI (`openai_responses`), Anthropic (`anthropic_messages`), Google Gemini (`google_gemini_native` — Neon, Carbon, Flash, Pro via en-tête `x-goog-api-key`, jamais `?key=` dans l'URL).
- **Locaux modernes (`local_loopback`)** : Ollama, LM Studio, `llama.cpp`, MLX (`mlx_lm.server`).
- **Auto-hébergés & privés (`self_hosted_private`)** : vLLM et endpoint générique `openai_compatible` avec CA privée PEM et mTLS client (l'endpoint `self_hosted_private` doit résoudre vers une adresse privée RFC 1918, CGNAT ou ULA).

## Lancer en 1 commande

```sh
make example-06-providers
```

Ou avec sonde live cloud (clé lue exclusivement depuis la RAM et nettoyée du trousseau ensuite) :

```sh
OPENAI_API_KEY="sk-..." sh examples/06-providers-configuration/run.sh
# Ou : ANTHROPIC_API_KEY="sk-ant-..." / GOOGLE_API_KEY="AIza..."
```

## Fichiers clés

- [`openai.json`](openai.json), [`anthropic.json`](anthropic.json), [`google-gemini.json`](google-gemini.json)
- [`local-ollama.json`](local-ollama.json), [`local-lmstudio.json`](local-lmstudio.json), [`local-llama-cpp.json`](local-llama-cpp.json), [`local-mlx.json`](local-mlx.json), [`local-vllm.json`](local-vllm.json)
- [`self-hosted-mtls.json`](self-hosted-mtls.json)
- [`run.sh`](run.sh) : enregistre les 9 profils via `unleash provider set`, exécute `unleash provider validate` et lance un test live si une clé ou Ollama local est disponible.

## Résultat attendu

- Les 9 profils sont enregistrés et validés (`unleash provider validate`) sans secret en clair ni avertissement.
- Si `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` ou `GOOGLE_API_KEY` est présent en RAM : tour conversationnel réel validé puis suppression complète du secret temporaire du trousseau.
