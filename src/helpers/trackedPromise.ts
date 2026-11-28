export class TrackedPromise<T> {
  private _original: Promise<T> | T;
  private _promise: Promise<T>;
  private state: "pending" | "fulfilled" | "rejected";

  constructor(promiseOrValue: Promise<T> | T) {
    this._original = promiseOrValue;

    if (promiseOrValue instanceof Promise) {
      this.state = "pending";
      this._promise = promiseOrValue.then(
        (value) => {
          this.state = "fulfilled";
          return value;
        },
        (reason) => {
          this.state = "rejected";
          throw reason;
        },
      );
    } else {
      this.state = "fulfilled";
      this._promise = Promise.resolve(promiseOrValue);
    }
  }

  getOriginal(): Promise<T> | T {
    return this._original;
  }

  get isPending(): boolean {
    return this.state === "pending";
  }

  get isFulfilled(): boolean {
    return this.state === "fulfilled";
  }

  get isRejected(): boolean {
    return this.state === "rejected";
  }

  then<TResult1 = T, TResult2 = never>(
    onfulfilled?: ((value: T) => TResult1 | PromiseLike<TResult1>) | null,
    onrejected?: ((reason: any) => TResult2 | PromiseLike<TResult2>) | null
  ): Promise<TResult1 | TResult2> {
    return this._promise.then(onfulfilled, onrejected);
  }

  catch<TResult = never>(
    onrejected?: ((reason: any) => TResult | PromiseLike<TResult>) | null
  ): Promise<T | TResult> {
    return this._promise.catch(onrejected);
  }

  finally(onfinally?: (() => void) | null): Promise<T> {
    return this._promise.finally(onfinally);
  }
}