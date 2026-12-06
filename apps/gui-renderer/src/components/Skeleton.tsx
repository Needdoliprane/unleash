// SPDX-License-Identifier: Apache-2.0

export type SkeletonVariant = "inline" | "list" | "space";

export function Skeleton({
  label = "Chargement…",
  variant = "list",
  className,
  testId,
}: {
  label?: string;
  variant?: SkeletonVariant;
  className?: string;
  testId?: string;
}) {
  const groupClass = [
    "skeleton-group",
    variant === "space" ? "skeleton-space" : "",
    className ?? "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div
      role="status"
      aria-busy="true"
      className={groupClass}
      {...(testId ? { "data-testid": testId } : {})}
    >
      <span className="sr-only">{label}</span>
      {variant === "space" ? (
        <>
          <span aria-hidden="true" className="skeleton-line skeleton-line-title" />
          <span aria-hidden="true" className="skeleton-line skeleton-line-medium" />
          <span aria-hidden="true" className="skeleton-card" />
          <span aria-hidden="true" className="skeleton-card" />
        </>
      ) : variant === "inline" ? (
        <>
          <span aria-hidden="true" className="skeleton-line skeleton-line-medium" />
          <span aria-hidden="true" className="skeleton-line skeleton-line-short" />
        </>
      ) : (
        <>
          <span aria-hidden="true" className="skeleton-line skeleton-line-short" />
          <span aria-hidden="true" className="skeleton-line" />
          <span aria-hidden="true" className="skeleton-line skeleton-line-medium" />
        </>
      )}
    </div>
  );
}
