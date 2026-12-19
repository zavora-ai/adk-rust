- **Sandboxed Windows commands run Git's MSYS2 programs again** (`adk-sandbox`): Git for
  Windows 2.56.1(2) builds `msys-2.0.dll` with ASLR, so the call's private copy of the runtime
  was mapped elsewhere than Git's own, and every program of the installation a restricted-token
  shell started — `ls`, `sleep`, `cat` — exited with status 127 at once. The private copy is now
  relocated to the address where the installation's runtime is mapped, with ASLR off.
