// SPDX-License-Identifier: Apache-2.0

import type { ReactNode } from "react";
import { Button, Dialog, Heading, Modal, ModalOverlay } from "react-aria-components";
import { X } from "lucide-react";

export function Drawer({
  isOpen,
  onClose,
  title,
  subtitle,
  children,
  size = "md",
}: {
  readonly isOpen: boolean;
  readonly onClose: () => void;
  readonly title: string;
  readonly subtitle?: string;
  readonly children: ReactNode;
  readonly size?: "sm" | "md" | "lg";
}) {
  if (!isOpen) return null;
  return (
    <ModalOverlay
      className="ui-drawer-backdrop"
      isOpen={isOpen}
      isDismissable
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <Modal className={`ui-drawer-modal ui-drawer-${size}`}>
        <Dialog className="ui-drawer-dialog">
          <div className="ui-drawer-header">
            <div className="ui-drawer-heading">
              <Heading slot="title" className="ui-drawer-title">
                {title}
              </Heading>
              {subtitle ? <p className="ui-drawer-subtitle">{subtitle}</p> : null}
            </div>
            <Button
              className="shell-icon-button ui-drawer-close"
              aria-label="Fermer le panneau"
              onPress={onClose}
            >
              <X size={16} strokeWidth={1.85} aria-hidden="true" />
            </Button>
          </div>
          <div className="ui-drawer-body">{children}</div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
