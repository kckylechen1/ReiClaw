import type { ButtonHTMLAttributes, ReactNode } from 'react';
import { Link, type LinkProps } from 'react-router-dom';

export type ButtonVariant = 'primary' | 'ghost' | 'danger';
export type ButtonSize = 'sm' | 'md';

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  size?: ButtonSize;
  children?: ReactNode;
}

export interface IconButtonProps
  extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'aria-label'> {
  /** Required accessible name mapped to both `aria-label` and `title`. */
  label: string;
  variant?: ButtonVariant;
  size?: ButtonSize;
  children: ReactNode;
}

export interface ButtonLinkProps extends LinkProps {
  variant?: ButtonVariant;
  size?: ButtonSize;
  children?: ReactNode;
}

const base =
  'inline-flex items-center justify-center gap-1.5 font-medium whitespace-nowrap ' +
  'rounded-[var(--radius-md)] border transition-colors duration-150 ' +
  'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] ' +
  'focus-visible:ring-offset-2 focus-visible:ring-offset-pc-base ' +
  'disabled:opacity-40 disabled:cursor-not-allowed disabled:pointer-events-none ' +
  'cursor-pointer select-none';

const sizes: Record<ButtonSize, string> = {
  sm: 'h-7 px-2.5 text-[13px]',
  md: 'h-9 px-3.5 text-sm',
};

const iconSizes: Record<ButtonSize, string> = {
  sm: 'h-7 w-7',
  md: 'h-9 w-9',
};

const variants: Record<ButtonVariant, string> = {
  // Accent fill with a fixed dark foreground that stays legible on the
  // light-to-mid accents this design system ships (>= AA on the Operator accents).
  primary:
    'bg-pc-accent border-transparent text-[#0b1220] hover:bg-pc-accent-light ' +
    'active:brightness-95',
  // Transparent until hovered — the calm default for secondary actions.
  // `--pc-hover` has no @theme utility, so the hover bg uses an arbitrary value.
  ghost:
    'bg-transparent border-pc-border text-pc-text-secondary ' +
    'hover:bg-[var(--pc-hover)] hover:text-pc-text hover:border-pc-border-strong',
  // Tinted destructive action.
  danger:
    'bg-status-error/10 border-status-error/25 text-status-error ' +
    'hover:bg-status-error/15',
};

const iconVariants: Record<ButtonVariant, string> = {
  primary: variants.primary,
  ghost:
    'bg-transparent border-transparent text-pc-text-muted ' +
    'hover:bg-[var(--pc-hover)] hover:text-pc-text',
  danger:
    'bg-transparent border-transparent text-status-error ' +
    'hover:bg-status-error/15',
};

function buttonClasses(
  variant: ButtonVariant,
  size: ButtonSize,
  className = '',
): string {
  return [base, sizes[size], variants[variant], className]
    .filter(Boolean)
    .join(' ');
}

/**
 * Operator Console button.
 *
 * Three calm variants (primary accent, ghost, danger) with a strong
 * focus-visible ring. Forwards all native button props.
 */
export function Button({
  variant = 'primary',
  size = 'md',
  className = '',
  type,
  children,
  ...rest
}: ButtonProps) {
  return (
    <button
      type={type ?? 'button'}
      className={buttonClasses(variant, size, className)}
      {...rest}
    >
      {children}
    </button>
  );
}

/**
 * Accessible icon-only button.
 *
 * Enforces a required `label` prop at compile time (mapped to `aria-label` and
 * `title`) and marks the icon container `aria-hidden="true"` so decorative
 * icons are not announced redundantly by assistive technologies.
 */
export function IconButton({
  label,
  variant = 'ghost',
  size = 'sm',
  className = '',
  type,
  title,
  children,
  ...rest
}: IconButtonProps) {
  const classes = [base, iconSizes[size], iconVariants[variant], className]
    .filter(Boolean)
    .join(' ');

  return (
    <button
      type={type ?? 'button'}
      aria-label={label}
      title={title ?? label}
      className={classes}
      {...rest}
    >
      <span aria-hidden="true" className="inline-flex items-center justify-center">
        {children}
      </span>
    </button>
  );
}

/**
 * React Router `Link` styled with Operator Console `Button` tokens.
 *
 * Renders a single `<a>` element instead of nesting `<Button>` inside `<Link>`.
 */
export function ButtonLink({
  variant = 'primary',
  size = 'md',
  className = '',
  children,
  ...rest
}: ButtonLinkProps) {
  return (
    <Link className={buttonClasses(variant, size, className)} {...rest}>
      {children}
    </Link>
  );
}

export default Button;
