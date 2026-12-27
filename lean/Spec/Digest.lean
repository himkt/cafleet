import Spec.Guide

namespace Digest

private def required (value : Option α) (message : String) : Except String α :=
  match value with
  | some found => .ok found
  | none => .error message

private def roundConstants : List UInt32 :=
  [0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
   0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
   0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
   0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
   0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
   0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
   0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
   0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2]

private structure HashState where
  a : UInt32
  b : UInt32
  c : UInt32
  d : UInt32
  e : UInt32
  f : UInt32
  g : UInt32
  h : UInt32

private def rotate (word bits : UInt32) : UInt32 :=
  (word >>> bits) ||| (word <<< (32 - bits))

private def HashState.round (state : HashState) (constant word : UInt32) : HashState :=
  let sigma1 := rotate state.e 6 ^^^ rotate state.e 11 ^^^ rotate state.e 25
  let choice := (state.e &&& state.f) ^^^ ((~~~state.e) &&& state.g)
  let t1 := state.h + sigma1 + choice + constant + word
  let sigma0 := rotate state.a 2 ^^^ rotate state.a 13 ^^^ rotate state.a 22
  let majority := (state.a &&& state.b) ^^^ (state.a &&& state.c) ^^^ (state.b &&& state.c)
  ⟨t1 + sigma0 + majority, state.a, state.b, state.c, state.d + t1, state.e, state.f, state.g⟩

private def HashState.add (x y : HashState) : HashState :=
  ⟨x.a+y.a, x.b+y.b, x.c+y.c, x.d+y.d, x.e+y.e, x.f+y.f, x.g+y.g, x.h+y.h⟩

private def byteBE (number : Nat) (index : Nat) : UInt8 :=
  (number / 256 ^ index % 256).toUInt8

private def padded (input : ByteArray) : ByteArray :=
  let zeros := (119 - input.size % 64) % 64
  let len := (List.range 8).reverse.map (byteBE (8 * input.size))
  input ++ ⟨(128 :: List.replicate zeros 0 ++ len).toArray⟩

private def HashState.compress (state : HashState) (buffer : ByteArray)
    (offset : Nat) : Except String HashState := do
  let mut words : Array UInt32 := #[]
  for word in List.range 16 do
    let mut value : UInt32 := 0
    for byte in List.range 4 do
      let next ← required buffer.data[offset + 4 * word + byte]? "incomplete SHA-256 block"
      value := (value <<< 8) ||| next.toUInt32
    words := words.push value
  for index in List.range 48 do
    let a ← required words[index]? "missing SHA-256 schedule word"
    let b ← required words[index + 1]? "missing SHA-256 schedule word"
    let c ← required words[index + 9]? "missing SHA-256 schedule word"
    let d ← required words[index + 14]? "missing SHA-256 schedule word"
    let sigma0 := rotate b 7 ^^^ rotate b 18 ^^^ (b >>> 3)
    let sigma1 := rotate d 17 ^^^ rotate d 19 ^^^ (d >>> 10)
    words := words.push (a + sigma0 + c + sigma1)
  let computed := (roundConstants.zip words.toList).foldl
    (fun current (constant, word) => current.round constant word) state
  return state.add computed

private def wordHex (word : UInt32) : String :=
  String.ofList ((List.range 8).reverse.map fun index =>
    let digit := word.toNat / 16 ^ index % 16
    Char.ofNat (if digit < 10 then 48 + digit else 87 + digit))

def sha256 (input : ByteArray) : Except String String := do
  let buffer := padded input
  let initial : HashState := ⟨0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19⟩
  let state ← (List.range (buffer.size / 64)).foldlM
    (fun state index => state.compress buffer (64 * index)) initial
  return String.join ([state.a, state.b, state.c, state.d, state.e, state.f, state.g, state.h].map wordHex)

attribute [spec_entry] sha256

end Digest

attribute [guide_entry] Digest.sha256
