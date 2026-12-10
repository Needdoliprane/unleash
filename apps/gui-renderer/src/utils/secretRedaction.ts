// SPDX-License-Identifier: Apache-2.0

export type SecretRedactionResult = {
  readonly redacted: string;
  readonly redactionCount: number;
  readonly categories: readonly string[];
};

type RedactionRule = {
  readonly category: string;
  readonly pattern: RegExp;
  readonly replace: string | ((match: string, ...groups: string[]) => string);
};

const REDACTION_RULES: readonly RedactionRule[] = [
  {
    category: "pem_private_key",
    pattern: /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/g,
    replace: "[CLÉ_PRIVÉE_MASQUÉE]",
  },
  {
    category: "google_api_key",
    pattern: /\bAIza[0-9A-Za-z_-]{20,}\b/g,
    replace: "[CLÉ_API_MASQUÉE]",
  },
  {
    category: "provider_secret_key",
    pattern: /\bsk-(?:ant-|or-|proj-|live-|test-)?[A-Za-z0-9_-]{16,}\b/g,
    replace: "[CLÉ_API_MASQUÉE]",
  },
  {
    category: "github_token",
    pattern: /\bgh[pousr]_[A-Za-z0-9_]{20,}\b/g,
    replace: "[JETON_MASQUÉ]",
  },
  {
    category: "bearer_header",
    pattern: /\b(Authorization\s*:\s*Bearer\s+)[^\s"'`]+/gi,
    replace: "$1[JETON_MASQUÉ]",
  },
  {
    category: "bearer_token",
    pattern: /\b(Bearer\s+)[A-Za-z0-9._~+/=-]{12,}\b/gi,
    replace: "$1[JETON_MASQUÉ]",
  },
  {
    category: "cookie_header",
    pattern: /\b((?:Set-)?Cookie\s*:\s*)[^\r\n]+/gi,
    replace: "$1[COOKIE_MASQUÉ]",
  },
  {
    category: "session_cookie",
    pattern: /\b(unleash_session\s*=\s*)[^;\s"'`]+/gi,
    replace: "$1[SESSION_MASQUÉE]",
  },
  {
    category: "url_query_secret",
    pattern: /([?&](?:key|api_key|apikey|token|access_token|secret|password)=)[^&\s"'`]+/gi,
    replace: "$1[SECRET_MASQUÉ]",
  },
  {
    category: "url_userinfo",
    pattern: /(https?:\/\/)([^:@\s/]+):([^@\s/]+)@/gi,
    replace: "$1[IDENTIFIANT_MASQUÉ]:[MOT_DE_PASSE_MASQUÉ]@",
  },
  {
    category: "key_value_secret",
    pattern:
      /(\b(?:x-goog-api-key|x-api-key|api[_-]?key|password|passwd|client_secret|secret_token|access_token|refresh_token)\b\s*[:=]\s*["']?)[^\s"',;}{`]+(["']?)/gi,
    replace: "$1[SECRET_MASQUÉ]$2",
  },
];

/**
 * Expurge strictement clés API, jetons Bearer, cookies, clés PEM, mots de passe
 * et paramètres `?key=` avant toute construction de prompt ou affichage de diagnostic.
 */
export function redactSecretsForAiPrompt(input: string): SecretRedactionResult {
  let current = input;
  let redactionCount = 0;
  const categories = new Set<string>();

  for (const rule of REDACTION_RULES) {
    let matchedInRule = 0;
    current = current.replace(rule.pattern, (...args: unknown[]) => {
      matchedInRule += 1;
      if (typeof rule.replace === "string") {
        const fullMatch = typeof args[0] === "string" ? args[0] : "";
        return rule.replace.replace(/\$(\d+)/g, (_, idxStr: string) => {
          const idx = Number.parseInt(idxStr, 10);
          const groupVal = args[idx];
          return typeof groupVal === "string" ? groupVal : fullMatch;
        });
      }
      const match = typeof args[0] === "string" ? args[0] : "";
      const groups = args.slice(1).filter((v): v is string => typeof v === "string");
      return rule.replace(match, ...groups);
    });
    if (matchedInRule > 0) {
      redactionCount += matchedInRule;
      categories.add(rule.category);
    }
  }

  return {
    redacted: current,
    redactionCount,
    categories: [...categories],
  };
}
