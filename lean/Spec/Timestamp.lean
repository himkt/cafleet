import Std

namespace Timestamp

private def asciiDigit (c : Char) : Bool := '0' ≤ c && c ≤ '9'

private def digits (chars : List Char) : Option Nat :=
  if chars.isEmpty || !chars.all asciiDigit then none
  else some (chars.foldl (fun n c => n * 10 + c.toNat - '0'.toNat) 0)

private def offsetMinutes : List Char → Option Int
  | ['Z'] | ['z'] => some 0
  | [sign, a, b, ':', c, d] => do
    if !(sign == '+' || sign == '-' || sign == '−') then none else
      let h ← digits [a, b]
      let m ← digits [c, d]
      if h > 23 || m > 59 then none
      else some (if sign == '+' then Int.ofNat (60 * h + m) else -(Int.ofNat (60 * h + m)))
  | _ => none

private def fraction : List Char → Option (Nat × List Char)
  | '.' :: rest => do
    let fractionalDigits := rest.takeWhile asciiDigit
    let ns ← digits (fractionalDigits.take 9)
    return (ns * 10 ^ (9 - fractionalDigits.length), rest.drop fractionalDigits.length)
  | rest => some (0, rest)

private def monthLength (year month : Nat) : Nat :=
  let leap := year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
  if month == 2 then if leap then 29 else 28
  else if [4, 6, 9, 11].contains month then 30 else 31

private def epochDays (year month day : Nat) : Int :=
  let y := Int.ofNat year - 1
  let daysOfYears := 365 * y + y / 4 - y / 100 + y / 400
  let priorMonths := (List.range (month - 1)).foldl (fun sum m => sum + monthLength year (m + 1)) 0
  daysOfYears + priorMonths + day - 1 - 719162

def parse (timestamp : String) : Option Int := do
  let y₁ :: y₂ :: y₃ :: y₄ :: '-' :: mo₁ :: mo₂ :: '-' :: d₁ :: d₂ :: sep ::
    h₁ :: h₂ :: ':' :: m₁ :: m₂ :: ':' :: s₁ :: s₂ :: rest := timestamp.toList | none
  guard (['T', 't', ' '].contains sep)
  let year ← digits [y₁, y₂, y₃, y₄]
  let month ← digits [mo₁, mo₂]
  let day ← digits [d₁, d₂]
  let hour ← digits [h₁, h₂]
  let minute ← digits [m₁, m₂]
  let second ← digits [s₁, s₂]
  guard (month > 0 && month ≤ 12 && day > 0 && day ≤ monthLength year month &&
    hour ≤ 23 && minute ≤ 59 && second ≤ 60)
  let (ns, zone) ← fraction rest
  let offset ← offsetMinutes zone
  let seconds := epochDays year month day * 86400 + hour * 3600 + minute * 60 + min second 59 - offset * 60
  return seconds * 1000000000 + ns

end Timestamp
