import { Mark, Wordmark } from '../brand/Brand';

export function WelcomeLogo() {
  return (
    <div className="ob-logo">
      <svg className="ob-logo__mark" viewBox="0 0 52 44" aria-hidden>
        <Mark />
      </svg>
      <Wordmark className="ob-logo__word" />
    </div>
  );
}
