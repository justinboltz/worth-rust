import LedgerMath

open Aeneas Aeneas.Std Aeneas.Std.WP ledger_math

namespace Worth

/-- Sum of the first n split rows, in mathematical integers. -/
def subtotal (xs : List I128) (n : Nat) : Int :=
  ((xs.take n).map IScalar.val).sum

private theorem split_sum (parts : Slice I128)
    (size : parts.length ≤ 10^18)
    (bounded : ∀ i (h : i < parts.val.length), |parts.val[i].val| < (10: Int)^19) :
    valid_split_loop parts 0#i128 0#usize ⦃ total =>
      total.val = (parts.val.map IScalar.val).sum ⦄ := by
  unfold valid_split_loop
  apply loop.spec_decr_nat (fun p => parts.length - p.2.val)
    (fun p => p.2.val ≤ parts.length ∧ p.1.val = subtotal parts.val p.2.val ∧
      -(10^19 * (p.2.val : Int)) ≤ p.1.val ∧ p.1.val ≤ 10^19 * (p.2.val : Int))
  · rintro ⟨total, i⟩ ⟨hi, hs, lo, up⟩
    dsimp only at hi hs lo up
    simp only [valid_split_loop.body, UScalar.lt_equiv, Slice.len_val]
    split
    · rename_i h
      apply spec_bind (Slice.index_usize_spec parts i h)
      rintro x rfl
      have hb := abs_lt.mp (bounded i.val h)
      apply spec_bind (I128.add_spec (by rw [I128.min_eq]; omega) (by rw [I128.max_eq]; omega))
      intro total' ht
      apply spec_bind (Usize.add_spec (by scalar_tac))
      intro i' hi'
      simp only [spec_ok]
      have inc : i'.val = i.val + 1 := by simpa using hi'
      refine ⟨⟨by omega, ?_, by omega, by omega⟩, by omega⟩
      rw [inc, ht, hs]
      unfold subtotal
      rw [List.take_succ_eq_append_getElem (l := parts.val) h, List.map_append, List.sum_append]
      simp
    · have eq : i.val = parts.val.length := by change i.val = parts.length; omega
      simp [hs, subtotal, eq]
  · simp [subtotal]

/-- A successful split has at least two parts and accounts for every unit.
    The bounds cover NUMERIC(19,4) rows and every feasible request length. -/
theorem split_conservation (parent : I128) (parts : Slice I128)
    (size : parts.length ≤ 10^18)
    (bounded : ∀ i (h : i < parts.val.length), |parts.val[i].val| < (10: Int)^19) :
    valid_split parent parts ⦃ accepted => accepted = true ↔
      2 ≤ parts.length ∧ (parts.val.map IScalar.val).sum = parent.val ⦄ := by
  unfold valid_split
  simp only [UScalar.lt_equiv, Slice.len_val]
  split
  · simp; scalar_tac
  · apply spec_bind (split_sum parts size bounded)
    intro total ht
    simp [IScalar.eq_equiv, ht]
    scalar_tac

/-- The two import paths must refuse existing and conflicting source IDs even
    if the user opts in to keeping possible duplicates. -/
theorem import_policy (seen conflict duplicate selected : Bool) :
    should_import seen conflict duplicate selected =
      .ok (!seen && !conflict && (!duplicate || selected)) := by
  cases seen <;> cases conflict <;> cases duplicate <;> cases selected <;> rfl

theorem replay_skipped (conflict duplicate selected : Bool) :
    should_import true conflict duplicate selected = .ok false := by
  simp [import_policy]

/-- A positive balance owed counts against net worth. -/
def contribution (debt : Bool) (balance : Int) := if debt then -balance else balance

private theorem sign_correct (b : I128) (debt : Bool) (h : b.val ≠ I128.min) :
    signed_balance b debt ⦃ x => x.val = contribution debt b.val ⦄ := by
  cases debt
  · simp [signed_balance, contribution]
  · simp only [signed_balance, contribution, ↓reduceIte]
    apply HNeg.hNeg.step
    scalar_tac

/-- Both before and after snapshots must include both accounts in one currency.
    A debit reduces an asset or increases a debt. A credit does the reverse. -/
theorem transfer_neutral (a b a' b' : I128) (debtA debtB : Bool) (amount : Int)
    (ha : a.val ≠ I128.min) (hb : b.val ≠ I128.min)
    (ha' : a'.val ≠ I128.min) (hb' : b'.val ≠ I128.min)
    (debit : a'.val = a.val - contribution debtA amount)
    (credit : b'.val = b.val + contribution debtB amount) :
    (do
      let x ← signed_balance a debtA
      let y ← signed_balance b debtB
      let x' ← signed_balance a' debtA
      let y' ← signed_balance b' debtB
      pure (x, y, x', y')) ⦃ x y x' y' => x.val + y.val = x'.val + y'.val ⦄ := by
  apply spec_bind (sign_correct a debtA ha)
  intro x hx
  apply spec_bind (sign_correct b debtB hb)
  intro y hy
  apply spec_bind (sign_correct a' debtA ha')
  intro x' hx'
  apply spec_bind (sign_correct b' debtB hb')
  intro y' hy'
  simp only [pure, spec_ok, uncurry'_pair]
  cases debtA <;> cases debtB <;> simp [contribution] at * <;> omega

/-- Allocation through the requested month, before current spending.
    A negative month offset means the budget has not started. -/
def allocation (monthly elapsed prior : Int) (rollover : Bool) : Int :=
  if elapsed < 0 then 0
  else if rollover then monthly * (elapsed + 1) - prior
  else monthly

/-- The database permits at most 19 digits with 2 decimal places for a budget.
    The month limit covers the entire Chrono date range. Spending totals are
    bounded well beyond what a single in-memory ledger can hold. -/
theorem budget_exact (monthly elapsed prior spent : I128) (rollover : Bool)
    (hm : 0 ≤ monthly.val ∧ monthly.val < 10^21)
    (he : elapsed.val < 10^7)
    (hp : 0 ≤ prior.val ∧ prior.val ≤ 10^37)
    (hs : 0 ≤ spent.val ∧ spent.val ≤ 10^37) :
    budget monthly elapsed rollover prior spent ⦃ available remaining =>
      available.val = allocation monthly.val elapsed.val prior.val rollover ∧
      remaining.val + spent.val = available.val ⦄ := by
  have limits : -10^37 ≤ allocation monthly.val elapsed.val prior.val rollover ∧
      allocation monthly.val elapsed.val prior.val rollover ≤ 10^28 := by
    unfold allocation
    split
    · omega
    · rename_i h
      have lo := Int.mul_nonneg hm.1 (show 0 ≤ elapsed.val + 1 by omega)
      have up := Int.mul_le_mul_of_nonneg_right hm.2.le (show 0 ≤ elapsed.val + 1 by omega)
      split <;> omega
  unfold budget
  refine spec_bind (Pₘ := fun a : I128 => a.val =
    allocation monthly.val elapsed.val prior.val rollover) ?_ ?_
  · simp only [IScalar.lt_equiv, allocation]
    split
    · simp_all
    · rename_i h
      have pos : 0 ≤ elapsed.val := by scalar_tac
      rw [ite_eq_right (by omega : ¬elapsed.val < 0)]
      split
      · apply spec_bind (I128.add_spec (by scalar_tac) (by scalar_tac))
        intro months eq
        have month_count : months.val = elapsed.val + 1 := by simpa using eq
        have lo := Int.mul_nonneg hm.1 (show 0 ≤ months.val by omega)
        have up := Int.mul_le_mul_of_nonneg_right hm.2.le (show 0 ≤ months.val by omega)
        apply spec_bind (I128.mul_spec (by rw [I128.min_eq]; omega) (by rw [I128.max_eq]; omega))
        intro gross hg
        apply spec_mono (I128.sub_spec (by rw [I128.min_eq]; omega) (by rw [I128.max_eq]; omega))
        intro net hn
        rw [hn, hg, month_count]
      · simp
  · intro available eq
    apply spec_bind (I128.sub_spec (by rw [I128.min_eq]; omega) (by rw [I128.max_eq]; omega))
    intro remaining hr
    simp [eq, hr]

open scoped Classical in
/-- Model the preview as a list of (source ID, conflict, duplicate, selected).
    IDs are scoped to one user and source. A committed batch adds the IDs of
    accepted rows to the next preview's set of existing IDs. -/
def acceptedIds {Key : Type} (seen : Set Key) (rows : List (Key × Bool × Bool × Bool)) : Set Key :=
  { k | ∃ c d s, (k, c, d, s) ∈ rows ∧
    should_import (decide (k ∈ seen)) c d s = .ok true }

theorem no_repeat_ids {Key : Type} (seen : Set Key) (first next : List (Key × Bool × Bool × Bool)) :
    Disjoint (acceptedIds seen first) (acceptedIds (seen ∪ acceptedIds seen first) next) := by
  rw [Set.disjoint_left]
  rintro k hk ⟨c, d, s, _, h⟩
  have existsAfter : k ∈ seen ∪ acceptedIds seen first := Or.inr hk
  simp [existsAfter, replay_skipped] at h

theorem unchanged_replay_empty {Key : Type} (seen : Set Key) (rows : List (Key × Bool × Bool × Bool)) :
    acceptedIds (seen ∪ acceptedIds seen rows) rows = ∅ := by
  apply Set.eq_empty_of_forall_notMem
  rintro k ⟨c, d, s, member, accepted⟩
  by_cases h : k ∈ seen ∪ acceptedIds seen rows
  · simp [h, replay_skipped] at accepted
  · have fresh : k ∉ seen := fun old => h (Or.inl old)
    apply h
    right
    exact ⟨c, d, s, member, by simpa [fresh, h] using accepted⟩

-- Check the transitive dependencies, including the translated Rust. Permit
-- only Lean's usual logical axioms, never 'sorry' or an assumed Rust result.
run_cmd do
  let claims := [``split_conservation, ``transfer_neutral, ``budget_exact,
               ``import_policy, ``replay_skipped, ``no_repeat_ids, ``unchanged_replay_empty]
  for claim in claims do
    let axioms ← Lean.collectAxioms claim
    for ax in axioms do
      unless [``propext, ``Classical.choice, ``Quot.sound].contains ax do
        Lean.throwError "{claim} depends on unexpected axiom {ax}"

end Worth
