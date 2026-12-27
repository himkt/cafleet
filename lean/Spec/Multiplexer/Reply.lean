import Spec.Wire

namespace Multiplexer.Reply

inductive Value where
  | null
  | bool (value : Bool)
  | string (value : String)
  | number (lexeme : String)
  | array (values : List Value)
  | object (fields : List (String × Value))
  deriving Repr

private def ws (c : Char) : Bool := [' ', '\t', '\r', '\n'].contains c

private def hexValue (c : Char) : Option Nat :=
  if '0' ≤ c && c ≤ '9' then some (c.toNat - 48)
  else if 'a' ≤ c && c ≤ 'f' then some (c.toNat - 87)
  else if 'A' ≤ c && c ≤ 'F' then some (c.toNat - 55)
  else none

private def codeUnit (input : List Char) : Option (Nat × List Char) := do
  let a :: b :: c :: d :: rest := input | none
  return ((← hexValue a) * 4096 + (← hexValue b) * 256 +
    (← hexValue c) * 16 + (← hexValue d), rest)

private def escaped (input : List Char) : Option (Char × List Char) :=
  match input with
  | '"' :: rest => some ('"', rest)
  | '\\' :: rest => some ('\\', rest)
  | '/' :: rest => some ('/', rest)
  | 'b' :: rest => some ('\x08', rest)
  | 'f' :: rest => some ('\x0c', rest)
  | 'n' :: rest => some ('\n', rest)
  | 'r' :: rest => some ('\r', rest)
  | 't' :: rest => some ('\t', rest)
  | 'u' :: rest => do
    let (first, remaining) ← codeUnit rest
    if first < 0xd800 || first > 0xdfff then
      return (Char.ofNat first, remaining)
    guard (first < 0xdc00)
    let '\\' :: 'u' :: low := remaining | none
    let (second, remaining) ← codeUnit low
    guard (0xdc00 ≤ second && second ≤ 0xdfff)
    return (Char.ofNat (0x10000 + (first - 0xd800) * 1024 + (second - 0xdc00)), remaining)
  | _ => none

private def readString : Nat → List Char → List Char → Option (String × List Char)
  | 0, _, _ => none
  | _ + 1, [], _ => none
  | _ + 1, '"' :: rest, reversed => some (String.ofList reversed.reverse, rest)
  | fuel + 1, '\\' :: rest, reversed => do
    let (c, remaining) ← escaped rest
    readString fuel remaining (c :: reversed)
  | fuel + 1, c :: rest, reversed =>
    if c.toNat < 32 then none else readString fuel rest (c :: reversed)

private def digit (c : Char) : Bool := '0' ≤ c && c ≤ '9'

private def span (predicate : Char → Bool) (input : List Char) : List Char × List Char :=
  (input.takeWhile predicate, input.dropWhile predicate)

private def digits (input : List Char) : Option (List Char × List Char) :=
  let (result, rest) := span digit input
  if result.isEmpty then none else some (result, rest)

private def fraction (input : List Char) : Option (List Char × List Char) :=
  match input with
  | '.' :: rest => (digits rest).map fun (value, tail) => ('.' :: value, tail)
  | _ => some ([], input)

private def sign (input : List Char) (positive : Bool) : List Char × List Char :=
  match input with
  | '-' :: rest => (['-'], rest)
  | '+' :: rest => if positive then (['+'], rest) else ([], input)
  | _ => ([], input)

private def exponentPart (input : List Char) : Option (List Char × List Char) :=
  match input with
  | c :: tail =>
    if c == 'e' || c == 'E' then do
      let (signChars, tail) := sign tail true
      let (value, rest) ← digits tail
      return (c :: signChars ++ value, rest)
    else some ([], input)
  | [] => some ([], [])

private def fromDecimal (mantissa : Nat) (scale : Int) : Float :=
  OfScientific.ofScientific mantissa (scale < 0) scale.natAbs

private def numberFloat (value : String) : Option Float := do
  let (signChars, digits) := sign value.toList false
  let (integer, tail) := span digit digits
  let (part, tail) ← fraction tail
  let (exp, remaining) ← exponentPart tail
  guard remaining.isEmpty
  let exponent ← if exp.isEmpty then some (0 : Int) else
    let (expSign, expDigits) := sign (exp.drop 1) true
    let abs ← (String.ofList expDigits).toNat?
    some (if expSign == ['-'] then -(Int.ofNat abs) else Int.ofNat abs)
  let mantissa ← (String.ofList (integer ++ part.drop 1)).toNat?
  let places : Int := exponent - (part.drop 1).length
  let order : Int := places + (toString mantissa).length - 1
  let positive ← if mantissa == 0 || order < -324 then some (0 : Float)
    else if order > 308 then none else some (fromDecimal mantissa places)
  guard (!positive.isInf && !positive.isNaN)
  return if signChars.isEmpty then positive else -positive

private def readNumber (input : List Char) : Option (String × List Char) := do
  let (signChars, tail) := sign input false
  let (integer, tail) ← match tail with
    | '0' :: rest => some (['0'], rest)
    | _ => digits tail
  let (point, tail) ← fraction tail
  let (scale, tail) ← exponentPart tail
  let lexeme := String.ofList (signChars ++ integer ++ point ++ scale)
  guard (numberFloat lexeme).isSome
  return (lexeme, tail)

private def storeField (fields : List (String × Value)) (key : String) (value : Value) :
    List (String × Value) :=
  match fields with
  | [] => [(key, value)]
  | current :: tail =>
    if current.1 == key then (key, value) :: tail else current :: storeField tail key value

mutual
  private def any : Nat → List Char → Option (Value × List Char)
    | 0, _ => none
    | fuel + 1, input =>
      match input.dropWhile ws with
      | 'n' :: 'u' :: 'l' :: 'l' :: rest => some (.null, rest)
      | 't' :: 'r' :: 'u' :: 'e' :: rest => some (.bool true, rest)
      | 'f' :: 'a' :: 'l' :: 's' :: 'e' :: rest => some (.bool false, rest)
      | '"' :: rest => (readString (rest.length + 1) rest []).map fun (value, tail) => (.string value, tail)
      | '[' :: rest =>
        match rest.dropWhile ws with
        | ']' :: tail => some (.array [], tail)
        | tail => arrayItems fuel tail []
      | '{' :: rest =>
        match rest.dropWhile ws with
        | '}' :: tail => some (.object [], tail)
        | tail => objectFields fuel tail []
      | raw => (readNumber raw).map fun (value, tail) => (.number value, tail)
  private def arrayItems : Nat → List Char → List Value → Option (Value × List Char)
    | 0, _, _ => none
    | fuel + 1, input, values => do
      let (value, rest) ← any fuel input
      match rest.dropWhile ws with
      | ']' :: tail => some (.array (value :: values).reverse, tail)
      | ',' :: tail => arrayItems fuel tail (value :: values)
      | _ => none
  private def objectFields : Nat → List Char → List (String × Value) → Option (Value × List Char)
    | 0, _, _ => none
    | fuel + 1, input, fields => do
      let '"' :: keyInput := input.dropWhile ws | none
      let (key, tail) ← readString (keyInput.length + 1) keyInput []
      let ':' :: tail := tail.dropWhile ws | none
      let (value, tail) ← any fuel tail
      let next := storeField fields key value
      match tail.dropWhile ws with
      | '}' :: tail => some (.object next, tail)
      | ',' :: tail => objectFields fuel tail next
      | _ => none
end

def parse (input : String) : Option Value := do
  let (value, tail) ← any (2 * input.length + 1) input.toList
  guard (tail.all ws)
  return value

def Value.field (object : Value) (key : String) : Option Value :=
  match object with
  | .object fields => (fields.find? (·.1 == key)).map Prod.snd
  | _ => none

def Value.path (value : Value) (keys : List String) : Option Value :=
  keys.foldlM Value.field value

def Value.text : Value → Option String
  | .string value => some value
  | _ => none

def Value.items : Value → Option (List Value)
  | .array values => some values
  | _ => none

def Value.int64 : Value → Option Int
  | .number value => do
    let n ← value.toInt?
    guard (value != "-0" && -(2 ^ 63 : Int) ≤ n && n < 2 ^ 63)
    return n
  | _ => none

def Value.float : Value → Option Float
  | .number value => numberFloat value
  | _ => none

private def scaleFraction (numerator denominator : Nat) (power : Int) : Nat × Nat :=
  if power ≥ 0 then (numerator * 10 ^ power.natAbs, denominator)
  else (numerator, denominator * 10 ^ power.natAbs)

private def exactMagnitude (bits : Nat) : Nat × Nat :=
  let storedExponent := bits / 2 ^ 52 % 2048
  let fraction := bits % 2 ^ 52
  let mantissa : Nat := if storedExponent == 0 then fraction else 2 ^ 52 + fraction
  let power : Int := (Int.ofNat (max 1 storedExponent)) - 1075
  if power ≥ 0 then (mantissa * 2 ^ power.natAbs, 1)
  else (mantissa, 2 ^ power.natAbs)

private def decimalOrder (numerator denominator : Nat) : Int :=
  let estimate : Int := (toString numerator).length - ((toString denominator).length : Int)
  let (n, d) := scaleFraction numerator denominator (-estimate)
  if n < d then estimate - 1 else estimate

private def shortestDigits (magnitude : Nat) : Option (Nat × Int) := Id.run do
  let (n, d) := exactMagnitude magnitude
  let order := decimalOrder n d
  for removed in List.range 17 do
    let power := order - (removed : Int)
    let (numerator, denominator) := scaleFraction n d (-power)
    let floor := numerator / denominator
    let residual := numerator % denominator
    let roundedUp := denominator < 2 * residual ||
      (denominator == 2 * residual && floor % 2 == 1)
    let candidates := if roundedUp then [floor + 1, floor] else [floor, floor + 1]
    if let some shortest := candidates.find? fun candidate =>
        (fromDecimal candidate power).toBits.toNat == magnitude then
      return some (shortest, power)
  return none

private def plain (digits : String) (position : Int) (ensureFraction : Bool) : String :=
  if position ≤ 0 then
    "0." ++ String.ofList (List.replicate position.natAbs '0') ++ digits
  else if (digits.length : Int) ≤ position then
    digits ++ String.ofList (List.replicate (position.toNat - digits.length) '0') ++
      (if ensureFraction then ".0" else "")
  else
    (digits.take position.toNat).toString ++ "." ++ (digits.drop position.toNat).toString

def shortestFloat (value : Float) (fixed : Bool) : Option String := do
  guard (!value.isNaN && !value.isInf)
  let bits := value.toBits.toNat
  let magnitude := bits % 2 ^ 63
  let signText := if bits ≥ 2 ^ 63 then "-" else ""
  if magnitude == 0 then return signText ++ (if fixed then "0" else "0.0")
  let (significand, scale) ← shortestDigits magnitude
  let digits := toString significand
  let position : Int := scale + digits.length
  let minimal := String.ofList (digits.toList.reverse.dropWhile (· == '0')).reverse
  let exponent := position - 1
  if fixed || (-5 ≤ exponent && exponent ≤ 15) then
    return signText ++ plain minimal position (!fixed)
  let tail := (minimal.drop 1).toString
  let decimal := (minimal.take 1).toString ++ (if tail.isEmpty then "" else "." ++ tail)
  return signText ++ decimal ++ "e" ++ (if exponent ≥ 0 then "+" else "") ++ toString exponent

def shortestNumber (lexeme : String) : Option String := do
  if let some integer := lexeme.toInt? then
    if lexeme != "-0" && -(2 ^ 63 : Int) ≤ integer && integer < 2 ^ 64 then
      return toString integer
  shortestFloat (← numberFloat lexeme) false

def compact (value : Value) (fuel : Nat) : Option String :=
  match fuel, value with
  | _, .null => some "null"
  | _, .bool value => some (toString value)
  | _, .string value => some (Wire.quote value)
  | _, .number value => shortestNumber value
  | 0, _ => none
  | fuel + 1, .array values => do
    let fields ← values.mapM (compact · fuel)
    return "[" ++ String.intercalate "," fields ++ "]"
  | fuel + 1, .object fields => do
    let fields ← fields.mapM fun (key, field) => do
      return Wire.quote key ++ ":" ++ (← compact field fuel)
    return "{" ++ String.intercalate "," fields ++ "}"

attribute [spec_entry] parse Value.int64 Value.float shortestFloat shortestNumber compact

end Multiplexer.Reply
