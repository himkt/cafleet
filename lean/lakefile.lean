import Lake
open Lake DSL

package «cafleet-spec» where
  leanOptions := #[⟨`warningAsError, true⟩]

lean_lib Spec
lean_lib ReviewSupport
