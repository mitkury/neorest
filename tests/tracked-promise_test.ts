import { TrackedPromise } from "../src/helpers/trackedPromise.ts";

Deno.test("tracked promises expose one settlement state", async () => {
  function expectState(p: TrackedPromise<number>, state: "pending" | "fulfilled" | "rejected") {
    if (p.isPending !== (state === "pending") ||
        p.isFulfilled !== (state === "fulfilled") ||
        p.isRejected !== (state === "rejected")) {
      throw new Error(`Expected only ${state} to be set`);
    }
  }

  expectState(new TrackedPromise(0), "fulfilled");
  const success = new TrackedPromise(Promise.resolve(7));
  expectState(success, "pending");
  if (await success !== 7) throw new Error("Unexpected result");
  expectState(success, "fulfilled");

  const failure = new Error("rejected");
  const original = Promise.reject<number>(failure);
  const rejected = new TrackedPromise(original);
  if (rejected.getOriginal() !== original) throw new Error("Lost original promise");
  expectState(rejected, "pending");
  if (await rejected.catch((error) => error) !== failure) throw new Error("Lost rejection");
  expectState(rejected, "rejected");
});
