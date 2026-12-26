#!/usr/bin/env python3
"""Who owns an order placed with `vaultAddress`? Count it on recorded blocks.

Input: block files with one JSON block per line (`abci_block` plus `resps.Full`),
streamed line by line. Output: counts only; no address, hash or raw block.

Run with `python3 -I scripts/vault_scan.py <command> FILE [FILE ...] [--limit N]`:

  owner
      Native's response to every action has a `user`. For an action that carries
      `vaultAddress` V it is V. So the book owner is the response `user`. The
      test: walk the blocks in order, remember who placed each resting order
      (response `user`, and whether the placing action carried vaultAddress),
      and for every later cancel or modify by oid or cloid count native's answer
      by whether the acting `user` equals the placer's, and by whether either
      action carried vaultAddress. Same user must succeed, another user must
      be refused with "never placed", whichever way each was signed.
  census
      Per file: blocks that carry vaultAddress on an order-flow action, and how
      many of those the adapter would still mark Unsupported for a reason that
      can be read from the block alone (builder fee, trigger leg, reduce-only
      leg, other tif, grouping, null response user). This is not a replay: no
      seed book exists for these heights.

Tests: `python3 -I scripts/test_vault_scan.py`.
"""

import collections
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from margin_scan import answered, paired  # noqa: E402

FLOW = ("order", "modify", "batchModify", "cancel", "cancelByCloid")
OK_TIF = ("Gtc", "Alo", "Ioc")


def blocks(path, limit=None):
    """Stream one parsed block per line; never loads the file whole."""
    with open(path, "r") as f:
        for i, line in enumerate(f):
            if limit is not None and i >= limit:
                return
            yield json.loads(line)


def actions(b):
    """Yield (signed_action, response) of every action of a block, in block order."""
    for (_, bd), (_, rs) in paired(b["abci_block"]["signed_action_bundles"], b["resps"]["Full"], "bundles"):
        for sa, r in paired(bd["signed_actions"], rs, "actions"):
            yield sa, r


def statuses(r):
    """Per-leg statuses of an ok response, else None."""
    res = r["res"]
    if res["status"] != "ok":
        return None
    resp = res["response"]
    data = resp.get("data") if isinstance(resp, dict) else None
    return data.get("statuses") if isinstance(data, dict) else None


def err_of(r, i):
    """Native's error text for leg i of a response, or None when accepted."""
    res = r["res"]
    if res["status"] != "ok":
        return str(res["response"])
    st = statuses(r)
    if st is None or i >= len(st):
        return None
    s = st[i]
    return s["error"] if isinstance(s, dict) and "error" in s else None


def with_answer(items, r):
    """The legs native answered, and the number of legs it did not (`answered`).
    An answer for the whole action is an answer for every leg."""
    st = statuses(r)
    if st is None:
        return items, 0
    pairs, unanswered = answered(items, st)
    return [item for item, _ in pairs], unanswered


def fold_kind(err):
    """Coarse class of a cancel or modify answer."""
    if err is None:
        return "ok"
    if "never placed, already canceled" in err:
        return "never-placed"
    if "Cannot modify canceled or filled" in err:
        return "cannot-modify"
    return "other"


def relation(placer_vaulted, same_user, acts_vaulted):
    if not same_user:
        return "other user"
    p = "vault" if placer_vaulted else "no vault"
    w = "vault" if acts_vaulted else "no vault"
    return f"same user, placed {p}, acts {w}"


class Owner:
    """Counts for the ownership question (see the module doc)."""

    def __init__(self):
        self.placed = {}  # oid -> (user, placed with vaultAddress?)
        self.cloids = {}  # (user, cloid) -> placed with vaultAddress?
        self.by_oid = collections.Counter()  # (relation, answer) -> n
        self.by_cloid = collections.Counter()  # same user only: cloids are per user
        self.user_vs_vault = collections.Counter()  # (kind, relation) -> n
        self.one_error = collections.Counter()  # kind -> actions of several legs with one error
        self.unanswered = collections.Counter()  # kind -> their legs after the first, not judged

    def add_block(self, b):
        for sa, r in actions(b):
            act = sa["action"]
            kind = act.get("type")
            if kind not in FLOW:
                continue
            user = r.get("user")
            v = sa.get("vaultAddress")
            if v is not None:
                self.user_vs_vault[(kind, "user == vaultAddress" if user == v else "user != vaultAddress")] += 1
            _, unanswered = with_answer(act.get("orders") or act.get("modifies") or act.get("cancels") or [act], r)
            if unanswered:
                self.one_error[kind] += 1
                self.unanswered[kind] += unanswered
            if kind in ("order", "batchModify"):
                self._learn(act, r, user, v is not None)
            if kind != "order":
                self._judge(act, r, user, v is not None)

    def _learn(self, act, r, user, vaulted):
        if statuses(r) is None:
            return
        legs = act["orders"] if act["type"] == "order" else [m["order"] for m in act["modifies"]]
        for o, s in answered(legs, statuses(r))[0]:
            if not isinstance(s, dict):
                continue
            if "resting" in s:
                self.placed[s["resting"]["oid"]] = (user, vaulted)
            c = o.get("c")
            if c is not None and ("resting" in s or "filled" in s):
                self.cloids[(user, c)] = vaulted

    def _judge(self, act, r, user, vaulted):
        kind = act["type"]
        if kind == "cancel":
            refs = [("oid", c["o"]) for c in act["cancels"]]
        elif kind == "cancelByCloid":
            refs = [("cloid", c["cloid"]) for c in act["cancels"]]
        elif kind == "modify":
            refs = [("oid" if isinstance(act["oid"], int) else "cloid", act["oid"])]
        else:
            refs = [("oid" if isinstance(m["oid"], int) else "cloid", m["oid"]) for m in act["modifies"]]
        for i, (how, ref) in enumerate(with_answer(refs, r)[0]):
            ans = fold_kind(err_of(r, i))
            if how == "oid":
                placer = self.placed.get(ref)
                if placer is not None:
                    self.by_oid[(relation(placer[1], placer[0] == user, vaulted), ans)] += 1
            elif (user, ref) in self.cloids:
                self.by_cloid[(relation(self.cloids[(user, ref)], True, vaulted), ans)] += 1


def owner(block_iter):
    o = Owner()
    for b in block_iter:
        o.add_block(b)
    return o


def print_owner(o, out=sys.stdout):
    for name, c in (("by oid", o.by_oid), ("by cloid", o.by_cloid)):
        for (rel, ans), n in sorted(c.items()):
            print(f"{name}\t{rel}\t{ans}\tn={n}", file=out)
    for (kind, rel), n in sorted(o.user_vs_vault.items()):
        print(f"response user\t{kind}\t{rel}\tn={n}", file=out)
    for kind, n in sorted(o.one_error.items()):
        print(f"one error for several legs\t{kind}\tactions={n}\tlegs without an answer={o.unanswered[kind]}", file=out)


def order_legs(act):
    t = act["type"]
    if t == "order":
        return act["orders"]
    if t == "modify":
        return [act["order"]]
    if t == "batchModify":
        return [m["order"] for m in act["modifies"]]
    return []


def other_blockers(sa, r):
    """Reasons visible in one action alone that keep the adapter from running it."""
    act = sa["action"]
    out = set()
    if r.get("user") is None:
        out.add("response user null")
    if act.get("type") == "order":
        if act.get("builder") is not None:
            out.add("builder fee")
        g = act.get("grouping")
        if not (g == "na" or (isinstance(g, dict) and "p" in g)):
            out.add("grouping")
    for o in order_legs(act):
        if o.get("r"):
            out.add("reduce-only leg")
        t = o.get("t", {})
        if "trigger" in t:
            out.add("trigger leg")
        elif t.get("limit", {}).get("tif") not in OK_TIF:
            out.add("other tif")
    return out


def census(block_iter):
    c = collections.Counter()
    for b in block_iter:
        c["blocks"] += 1
        has = other = False
        for sa, r in actions(b):
            if sa["action"].get("type") not in FLOW or sa.get("vaultAddress") is None:
                continue
            has = True
            c["vault actions"] += 1
            why = other_blockers(sa, r)
            other = other or bool(why)
            for w in why:
                c["vault action blocked by: " + w] += 1
        if has:
            c["blocks with a vault action"] += 1
            c["  of those, another blocker visible in the block" if other else "  of those, no other blocker visible in the vault actions"] += 1
    return c


def main(argv):
    if len(argv) < 3 or argv[1] not in ("owner", "census"):
        print(__doc__)
        return 2
    limit = None
    args = argv[2:]
    if "--limit" in args:
        i = args.index("--limit")
        limit = int(args[i + 1])
        del args[i : i + 2]
    for path in args:
        print(f"[{path.rsplit('/', 1)[-1]}]")
        if argv[1] == "owner":
            print_owner(owner(blocks(path, limit)))
        else:
            for k, n in sorted(census(blocks(path, limit)).items()):
                print(f"{k}\tn={n}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
