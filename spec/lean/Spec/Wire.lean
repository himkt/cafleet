import Spec.Digest

namespace Wire

inductive Value where
  | null
  | bool (value : Bool)
  | num (value : Lean.JsonNumber)
  | str (value : String)
  | arr (items : List Value)
  | obj (fields : List (String × Value))
  deriving Repr

private structure Cursor where
  input : Array Char
  index : Nat := 0

private def Cursor.peek (p : Cursor) : Option Char := p.input[p.index]?

private def Cursor.next (p : Cursor) : Cursor := { p with index := p.index + 1 }

private def Cursor.error (p : Cursor) (message : String) : String :=
  s!"JSON scalar {p.index + 1}: {message}"

private def Cursor.skipWhile (p : Cursor) (test : Char → Bool) : Cursor := Id.run do
  let mut cursor := p
  for ch in p.input[p.index:p.input.size] do
    if !test ch then break
    cursor := cursor.next
  return cursor

private def Cursor.space (p : Cursor) : Cursor :=
  p.skipWhile fun ch => ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n'

private def Cursor.expect (p : Cursor) (ch : Char) : Except String Cursor :=
  if p.peek == some ch then pure p.next else throw (p.error s!"expected {repr ch}")

private def hexValue (ch : Char) : Option Nat :=
  if '0' ≤ ch && ch ≤ '9' then some (ch.toNat - '0'.toNat)
  else if 'a' ≤ ch && ch ≤ 'f' then some (ch.toNat - 'a'.toNat + 10)
  else if 'A' ≤ ch && ch ≤ 'F' then some (ch.toNat - 'A'.toNat + 10)
  else none

private def hexQuad (p : Cursor) : Except String (Nat × Cursor) := do
  let mut cursor := p
  let mut value := 0
  for _ in [:4] do
    let some digit := cursor.peek.bind hexValue
      | throw (cursor.error "expected a hexadecimal digit")
    value := value * 16 + digit
    cursor := cursor.next
  return (value, cursor)

private def unicodeEscape (p : Cursor) : Except String (Char × Cursor) := do
  let (first, next) ← hexQuad p
  if first < 0xd800 || first ≥ 0xe000 then
    return (Char.ofNat first, next)
  if first ≥ 0xdc00 then throw (p.error "unexpected low surrogate")
  let pair ← (← next.expect '\\').expect 'u'
  let (second, last) ← hexQuad pair
  if second < 0xdc00 || second ≥ 0xe000 then
    throw (pair.error "expected a low surrogate")
  return (Char.ofNat (0x10000 + (first - 0xd800) * 1024 + (second - 0xdc00)), last)

private def escape (p : Cursor) : Except String (Char × Cursor) := do
  let ch ← match p.peek with
    | some '"' => pure '"'
    | some '\\' => pure '\\'
    | some '/' => pure '/'
    | some 'b' => pure '\x08'
    | some 'f' => pure '\x0c'
    | some 'n' => pure '\n'
    | some 'r' => pure '\r'
    | some 't' => pure '\t'
    | some 'u' => return ← unicodeEscape p.next
    | _ => throw (p.error "invalid string escape")
  return (ch, p.next)

private def string (p : Cursor) : Except String (String × Cursor) := do
  let mut cursor ← p.expect '"'
  let mut value := ""
  for _ in [cursor.index:p.input.size] do
    match cursor.peek with
    | some '"' => return (value, cursor.next)
    | some '\\' =>
      let (ch, next) ← escape cursor.next
      value := value.push ch
      cursor := next
    | some ch =>
      if ch.toNat < 0x20 then throw (cursor.error "unescaped control in string")
      value := value.push ch
      cursor := cursor.next
    | none => break
  throw (cursor.error "unterminated string")

private def digits (p : Cursor) : Except String (Nat × Nat × Cursor) := do
  let mut cursor := p
  let mut value := 0
  for ch in p.input[p.index:p.input.size] do
    if !ch.isDigit then break
    value := value * 10 + (ch.toNat - '0'.toNat)
    cursor := cursor.next
  let count := cursor.index - p.index
  if count == 0 then throw (p.error "expected a decimal digit")
  return (value, count, cursor)

private def powerOfTen (n : Nat) : Nat :=
  if n = 0 then 1
  else
    let half := powerOfTen (n / 2)
    half * half * (if n % 2 == 0 then 1 else 10)
termination_by n
decreasing_by omega

private def number (start : Cursor) : Except String (Lean.JsonNumber × Cursor) := do
  let negative := start.peek == some '-'
  let p := if negative then start.next else start
  let (whole, next) ← if p.peek == some '0' then pure (0, p.next) else do
    let (whole, _, next) ← digits p
    pure (whole, next)
  let (coefficient, scale, next) ← if next.peek == some '.' then do
    let (fraction, scale, next) ← digits next.next
    pure (whole * powerOfTen scale + fraction, scale, next)
  else pure (whole, 0, next)
  let scientific := next.peek == some 'e' || next.peek == some 'E'
  let (exponent, last) ← if scientific then do
    let sign := next.next
    let beginsWithSign := sign.peek == some '-' || sign.peek == some '+'
    let (exponent, _, last) ← digits (if beginsWithSign then sign.next else sign)
    pure ((if sign.peek == some '-' then -(exponent : Int) else exponent), last)
  else pure (0, next)
  let shift := exponent - (scale : Int)
  let magnitude :=
    if shift > 0 && coefficient != 0 then coefficient * powerOfTen shift.toNat
    else coefficient
  let decimalPlaces := (-shift).toNat
  -- Serde classifies exponent forms and signed zero as floating-point tokens.
  let (magnitude, decimalPlaces) := if (scientific || (negative && magnitude == 0)) && decimalPlaces == 0 then
    (magnitude * 10, 1)
  else (magnitude, decimalPlaces)
  let mantissa := if negative then -(magnitude : Int) else magnitude
  return (⟨mantissa, decimalPlaces⟩, last)

private def keyword (p : Cursor) (token : String) (value : Value) :
    Except String (Value × Cursor) := do
  let mut cursor := p
  for ch in token.toList do
    cursor ← cursor.expect ch
  return (value, cursor)

private def checkKeys (fields : List α) (keyOf : α → String)
    (duplicate : α → String) : Except String Unit := do
  let mut seen : Std.TreeSet String := {}
  for field in fields do
    let key := keyOf field
    if seen.contains key then throw (duplicate field)
    seen := seen.insert key

private def collection (p : Cursor) (closing : Char)
    (read : Nat → Cursor → Except String (α × Cursor))
    (finish : List α → Except String Value) : Except String (Value × Cursor) := do
  let mut cursor := p.next.space
  if cursor.peek == some closing then return (← finish [], cursor.next)
  let mut reversed := []
  let mut index := 1
  for _ in [cursor.index:p.input.size] do
    let (item, next) ← read index cursor
    reversed := item :: reversed
    index := index + 1
    let next := next.space
    if next.peek == some closing then return (← finish reversed.reverse, next.next)
    cursor := (← next.expect ',').space
  throw (cursor.error "unterminated collection")

private def duplicateAt (arrayIndices : List Nat) (scalar : Nat) (key : String) : String :=
  let location := match arrayIndices with
    | [] => ""
    | [index] => s!", array index {index}"
    | indices => ", array indices " ++ ", ".intercalate (indices.reverse.map toString)
  s!"JSON scalar {scalar}{location}: duplicate JSON object key {repr key}"

private def value : Nat → List Nat → Cursor → Except String (Value × Cursor)
  | 0, _, p => throw (p.error "expected a value")
  | depth + 1, arrayIndices, p => do
    match p.peek with
    | some '[' =>
      collection p ']' (fun index => value depth (index :: arrayIndices)) (pure ∘ .arr)
    | some '{' => collection p '}' (fun _ cursor => do
        let (key, next) ← string cursor
        let (item, next) ← value depth arrayIndices (← next.space.expect ':').space
        return ((cursor.index + 1, key, item), next)) (fun fields => do
          checkKeys fields (fun field => field.2.1)
            (fun (scalar, key, _) => duplicateAt arrayIndices scalar key)
          return .obj (fields.map Prod.snd))
    | some '"' =>
      let (text, next) ← string p
      return (.str text, next)
    | some 't' => keyword p "true" (.bool true)
    | some 'f' => keyword p "false" (.bool false)
    | some 'n' => keyword p "null" .null
    | some ch =>
      if ch == '-' || ch.isDigit then
        let (n, next) ← number p
        return (.num n, next)
      else throw (p.error "unexpected character")
    | none => throw (p.error "expected a value")

private def Value.toJson (input : Value) : Lean.Json := Id.run do
  match input with
  | .null => return .null
  | .bool b => return .bool b
  | .num n => return .num n
  | .str s => return .str s
  | .arr items =>
    let mut result := #[]
    for _h : item in items do
      result := result.push item.toJson
    return .arr result
  | .obj fields =>
    let mut result := ∅
    for _h : field in fields do
      result := result.insert field.1 field.2.toJson
    return .obj result
termination_by sizeOf input
decreasing_by
  · have := List.sizeOf_lt_of_mem _h
    simp_wf
    omega
  · have := List.sizeOf_lt_of_mem _h
    cases field
    simp_all
    omega

def parseOrdered (source : String) : Except String Value := do
  let p : Cursor := ⟨source.toList.toArray, 0⟩
  let (result, next) ← value p.input.size [] p.space
  if next.space.peek.isSome then throw (next.space.error "unexpected trailing input")
  return result

def parse (source : String) : Except String Lean.Json := do
  return (← parseOrdered source).toJson

def decodeUtf8 (bytes : ByteArray) : Except String String :=
  match String.fromUTF8? bytes with
  | some text => .ok text
  | none => .error "invalid UTF-8"

private def hexDigit (n : Nat) : Char :=
  Char.ofNat (if n < 10 then '0'.toNat + n else 'a'.toNat + (n - 10))

private def appendQuoted (out : String) (text : String) : String := Id.run do
  let mut out := out.push '"'
  for ch in text do
    out := match ch with
      | '"' => out ++ "\\\""
      | '\\' => out ++ "\\\\"
      | '\x08' => out ++ "\\b"
      | '\x0c' => out ++ "\\f"
      | '\n' => out ++ "\\n"
      | '\r' => out ++ "\\r"
      | '\t' => out ++ "\\t"
      | ch =>
        if ch.toNat < 0x20 then
          ((out ++ "\\u00").push (hexDigit (ch.toNat / 16))).push (hexDigit (ch.toNat % 16))
        else out.push ch
  return out.push '"'

def quote (text : String) : String := appendQuoted "" text

private def integer (n : Lean.JsonNumber) : Except String Int := do
  if n.mantissa == 0 then return 0
  if n.exponent == 0 then return n.mantissa
  if n.exponent ≥ (toString n.mantissa.natAbs).length then
    throw "CAFleet JSON output requires an integer"
  let divisor : Int := powerOfTen n.exponent
  if n.mantissa % divisor != 0 then throw "CAFleet JSON output requires an integer"
  return n.mantissa / divisor

private def appendValue (sortKeys : Bool) (out : String) (input : Value) :
    Except String String := do
  match input with
  | .null => return out ++ "null"
  | .bool b => return out ++ (if b then "true" else "false")
  | .num n => return out ++ toString (← integer n)
  | .str s => return appendQuoted out s
  | .arr items =>
    let mut out := out.push '['
    let mut separator := ""
    for _h : item in items do
      out ← appendValue sortKeys (out ++ separator) item
      separator := ","
    return out.push ']'
  | .obj fields =>
    checkKeys fields Prod.fst (fun (key, _) => s!"duplicate JSON object key {repr key}")
    let members := fields.attach
    let ordered := if sortKeys then
      members.mergeSort (fun a b => a.val.1 ≤ b.val.1)
    else members
    let mut out := out.push '{'
    let mut separator := ""
    for field in ordered do
      out ← appendValue sortKeys ((appendQuoted (out ++ separator) field.val.1).push ':')
        field.val.2
      separator := ","
    return out.push '}'
termination_by sizeOf input
decreasing_by
  · have := List.sizeOf_lt_of_mem _h
    simp_wf
    omega
  · have members := List.sizeOf_lt_of_mem field.property
    cases h : field.val
    simp_all
    omega

def encode (input : Value) : Except String String := appendValue false "" input

def canonical (input : Value) : Except String String := appendValue true "" input

def canonicalBytes (input : Value) : Except String ByteArray :=
  String.toUTF8 <$> canonical input

def canonicalDigest (input : Value) : Except String String := do
  Digest.sha256 (← canonicalBytes input)

attribute [spec_entry] parseOrdered parse decodeUtf8 quote encode canonical canonicalBytes
  canonicalDigest

end Wire

attribute [guide_entry] Wire.parseOrdered Wire.parse Wire.decodeUtf8 Wire.quote Wire.encode
  Wire.canonical
