type Schedule = (run: () => void, ms: number) => () => void;

const timeout: Schedule = (run, ms) => {
  const timer = setTimeout(run, ms);
  return () => clearTimeout(timer);
};

/**
 * Keeps a search box and the address in step. Typing reaches the address once
 * it pauses (Safari throttles replaceState); an address this page didn't write,
 * such as Back, cancels a pending write and sets the search.
 */
export class SearchAddress {
  private written: string;
  private cancel: (() => void) | null = null;

  constructor(
    address: string,
    private readonly schedule: Schedule = timeout,
    private readonly delay = 300,
  ) {
    this.written = address;
  }

  /** The address changed. True when this page didn't write it, so the search should follow it. */
  arrived(address: string): boolean {
    if (address === this.written) return false;
    this.go(address);
    return true;
  }

  /** The search now belongs at this address: it's written once typing pauses. */
  want(address: string, write: (address: string) => void): void {
    this.stop();
    if (address === this.written) return;
    this.cancel = this.schedule(() => {
      this.cancel = null;
      this.written = address;
      write(address);
    }, this.delay);
  }

  /** The page is going to this address itself, now. */
  go(address: string): void {
    this.stop();
    this.written = address;
  }

  stop(): void {
    this.cancel?.();
    this.cancel = null;
  }
}
