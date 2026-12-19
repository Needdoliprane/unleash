// SPDX-License-Identifier: Apache-2.0

import type { ReactNode } from "react";
import { MoreHorizontal } from "lucide-react";
import { Button, Menu, MenuItem, MenuTrigger, Popover, Separator } from "react-aria-components";

export type ActionOverflowMenuItem = {
  readonly id: string;
  readonly label: string;
  readonly icon?: ReactNode;
  readonly onAction: () => void;
  readonly disabled?: boolean;
  readonly destructive?: boolean;
  readonly separatorBefore?: boolean;
  readonly testId?: string;
};

export function ActionOverflowMenu({
  label,
  triggerLabel,
  items,
  testId,
  disabled = false,
}: {
  readonly label: string;
  readonly triggerLabel?: string;
  readonly items: readonly ActionOverflowMenuItem[];
  readonly testId?: string;
  readonly disabled?: boolean;
}) {
  if (items.length === 0) return null;
  const disabledKeys = items.filter((item) => item.disabled).map((item) => item.id);
  const byId = new Map(items.map((item) => [item.id, item]));

  return (
    <MenuTrigger>
      <Button
        className="control-button ui-overflow-trigger"
        aria-label={label}
        data-testid={testId}
        isDisabled={disabled}
      >
        <MoreHorizontal size={15} strokeWidth={1.85} aria-hidden="true" />
        {triggerLabel ? <span>{triggerLabel}</span> : null}
      </Button>
      <Popover className="ui-overflow-popover" placement="bottom end" offset={6}>
        <Menu
          className="ui-overflow-menu"
          aria-label={label}
          disabledKeys={disabledKeys}
          onAction={(key) => {
            const matched = byId.get(String(key));
            if (matched && !matched.disabled) {
              matched.onAction();
            }
          }}
        >
          {items.flatMap((item, index) => {
            const nodes: ReactNode[] = [];
            if (item.separatorBefore && index > 0) {
              nodes.push(<Separator key={`sep-${item.id}`} className="ui-overflow-separator" />);
            }
            nodes.push(
              <MenuItem
                key={item.id}
                id={item.id}
                textValue={item.label}
                className="ui-overflow-item"
                data-destructive={item.destructive ? "true" : undefined}
                data-testid={item.testId}
              >
                {item.icon ? (
                  <span className="ui-overflow-item-icon" aria-hidden="true">
                    {item.icon}
                  </span>
                ) : null}
                <span>{item.label}</span>
              </MenuItem>,
            );
            return nodes;
          })}
        </Menu>
      </Popover>
    </MenuTrigger>
  );
}
