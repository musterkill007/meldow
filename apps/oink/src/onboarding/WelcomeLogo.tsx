import { Mark, Wordmark } from '../brand/Brand';

export function WelcomeLogo({ leaving }: { leaving: boolean }) {
  return (
    <div className="ob-logo" data-leaving={leaving ? '' : undefined}>
      <svg className="ob-logo__mark" viewBox="0 0 52 44" aria-hidden>
        <Mark />
      </svg>
      <Wordmark className="ob-logo__word" />
    </div>
  );
}
