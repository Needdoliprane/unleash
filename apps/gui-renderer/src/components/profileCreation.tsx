// SPDX-License-Identifier: Apache-2.0

import { useEffect, useRef, useState } from "react";
import { Button } from "react-aria-components";
import { profileDetail } from "../ipc/providerProfileViews";
import type { CommandReceipt, GuiCommandInput, TransportAdapter } from "../ipc/types";

type Submission =
  | { state: "editing"; error?: string }
  | { state: "pending" }
  | { state: "unconfirmed"; request: GuiCommandInput; receiptId: string | null }
  | { state: "retryable"; request: GuiCommandInput }
  | { state: "stale" }
  | { state: "saved"; reference: string };

export function isEndpointWithoutCredentials(value: string) {
  try {
    const url = new URL(value);
    return (
      (url.protocol === "http:" || url.protocol === "https:") &&
      url.username === "" &&
      url.password === "" &&
      !/^https?:\/\/[^/]*@/iu.test(value) &&
      !/[?#]/u.test(value)
    );
  } catch {
    return false;
  }
}

export const DEFAULT_PROVIDER_LIMITS = {
  max_inflight: 1,
  connect_timeout_ms: 2000,
  queue_timeout_ms: 1000,
  load_timeout_ms: 180000,
  first_token_timeout_ms: 60000,
  generation_timeout_ms: 300000,
};

export function useProfileCreation(transport: TransportAdapter, onSaved: () => void) {
  const [submission, setSubmission] = useState<Submission>({ state: "editing" });
  const mounted = useRef(false);
  const inFlight = useRef(false);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  async function readVersion(request: GuiCommandInput, receiptId: string | null) {
    let reference: string | null = null;
    try {
      const { result } = await transport.executeQuery("GetProviderProfile", {
        project_id: request.project_id,
        payload: { profile_id: request.aggregate_id, profile_version: 1 },
      });
      const detail = profileDetail(result);
      if (
        detail.id === request.aggregate_id &&
        detail.version === 1 &&
        (receiptId === null || detail.configurationReceiptId === receiptId)
      ) {
        reference = detail.reference;
      }
    } catch {
      // The exact version remains unknown until the authority can be read.
    }
    if (!mounted.current) return;
    if (reference === null) {
      setSubmission({ state: "unconfirmed", request, receiptId });
    } else {
      setSubmission({ state: "saved", reference });
      onSaved();
    }
  }

  async function send(request: GuiCommandInput) {
    let receipt: CommandReceipt;
    try {
      receipt = await transport.submitCommand("SetProviderProfile", request);
    } catch (error) {
      if (!mounted.current) return;
      const failure = typeof error === "object" && error !== null ? error : {};
      const reason = "reason_code" in failure ? failure.reason_code : null;
      const code = "code" in failure ? failure.code : null;
      const retryClass = "retry_class" in failure ? failure.retry_class : null;
      if (code === "StaleFence" || reason === "STALE_AUTHORITY_GENERATION") {
        setSubmission({ state: "stale" });
      } else if (retryClass === "after_backoff") {
        setSubmission({ state: "retryable", request });
      } else if (
        retryClass === "never" &&
        (code === "InvalidArgument" || code === "ScopeDenied" || code === "CapabilityDenied")
      ) {
        setSubmission({ state: "editing", error: "Enregistrement refusé." });
      } else {
        await readVersion(request, null);
      }
      return;
    }
    if (!mounted.current) return;
    const matches =
      receipt.command_id === request.command_id && receipt.aggregate_id === request.aggregate_id;
    if (matches && (receipt.state === "blocked" || receipt.state === "rejected")) {
      setSubmission({ state: "editing", error: "Enregistrement refusé." });
      return;
    }
    const accepted =
      matches &&
      receipt.new_revision === 1 &&
      (receipt.state === "accepted" || receipt.state === "completed");
    await readVersion(request, accepted ? receipt.receipt_id : null);
  }

  function perform(action: () => Promise<void>) {
    if (inFlight.current) {
      return;
    }
    inFlight.current = true;
    setSubmission({ state: "pending" });
    void action().finally(() => {
      inFlight.current = false;
    });
  }

  return { submission, setSubmission, perform, send, readVersion };
}

export function ProfileCreationFeedback({
  creation,
  submitLabel = "Enregistrer le profil",
  disabled = false,
}: {
  creation: ReturnType<typeof useProfileCreation>;
  submitLabel?: string;
  disabled?: boolean;
}) {
  const { submission, perform, send, readVersion } = creation;
  const feedback = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    feedback.current?.focus();
  }, [submission]);

  return (
    <>
      {submission.state === "editing" || submission.state === "pending" ? (
        <div className="provider-create-actions">
          <Button
            className="control-button control-button-primary"
            type="submit"
            isPending={submission.state === "pending"}
            isDisabled={disabled}
          >
            {submitLabel}
          </Button>
          {submission.state === "editing" && submission.error ? (
            <p ref={feedback} role="alert" tabIndex={-1}>
              {submission.error}
            </p>
          ) : null}
          {submission.state === "pending" ? <p role="status">Enregistrement en cours…</p> : null}
        </div>
      ) : null}
      {submission.state === "saved" ? (
        <div>
          <p ref={feedback} role="status" tabIndex={-1}>
            Profil enregistré.
          </p>
          <details className="local-disclosure">
            <summary>Référence du profil</summary>
            <p className="mono">{submission.reference}</p>
          </details>
        </div>
      ) : null}
      {submission.state === "stale" ? (
        <p ref={feedback} role="alert" tabIndex={-1}>
          Le service local a redémarré. Vérifiez la portée et les profils avant de reprendre.
        </p>
      ) : null}
      {submission.state === "unconfirmed" ? (
        <div className="provider-create-actions">
          <p ref={feedback} role="alert" tabIndex={-1}>
            Résultat de l’enregistrement indisponible.
          </p>
          <Button
            className="control-button"
            onPress={() => {
              perform(() => readVersion(submission.request, submission.receiptId));
            }}
          >
            Relire le profil
          </Button>
        </div>
      ) : null}
      {submission.state === "retryable" ? (
        <div className="provider-create-actions">
          <p ref={feedback} role="alert" tabIndex={-1}>
            Enregistrement temporairement indisponible.
          </p>
          <Button
            className="control-button"
            onPress={() => {
              perform(() => send(submission.request));
            }}
          >
            Reprendre l’enregistrement
          </Button>
        </div>
      ) : null}
    </>
  );
}
