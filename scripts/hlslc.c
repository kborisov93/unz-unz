/* hlslc: what fxc.exe does for GPUI, through d3dcompiler_47.dll (on every Windows).
   usage: hlslc <file.hlsl> <entry> <profile> <out.cso> */
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
typedef struct Blob Blob;
typedef struct { HRESULT (WINAPI *QueryInterface)(Blob*, const void*, void**); ULONG (WINAPI *AddRef)(Blob*);
  ULONG (WINAPI *Release)(Blob*); void* (WINAPI *GetBufferPointer)(Blob*); SIZE_T (WINAPI *GetBufferSize)(Blob*); } BlobVtbl;
struct Blob { const BlobVtbl* v; };
typedef HRESULT (WINAPI *D3DCompileFn)(const void*, SIZE_T, const char*, const void*, void*, const char*, const char*,
  UINT, UINT, Blob**, Blob**);
int main(int argc, char** argv) {
  if (argc != 5) { fprintf(stderr, "usage: hlslc file entry profile out\n"); return 2; }
  FILE* f = fopen(argv[1], "rb"); if (!f) { perror(argv[1]); return 1; }
  fseek(f, 0, SEEK_END); long n = ftell(f); fseek(f, 0, SEEK_SET);
  char* src = malloc(n); fread(src, 1, n, f); fclose(f);
  HMODULE dll = LoadLibraryA("d3dcompiler_47.dll"); if (!dll) { fprintf(stderr, "no d3dcompiler_47.dll\n"); return 1; }
  D3DCompileFn compile = (D3DCompileFn)GetProcAddress(dll, "D3DCompile");
  Blob *code = NULL, *errors = NULL;
  /* (void*)1 = the standard #include handler; 1<<15 = optimization level 3 (fxc /O3) */
  HRESULT hr = compile(src, n, argv[1], NULL, (void*)1, argv[2], argv[3], 1u << 15, 0, &code, &errors);
  if (errors) fprintf(stderr, "%s", (char*)errors->v->GetBufferPointer(errors));
  if (FAILED(hr)) { fprintf(stderr, "failed: 0x%lx\n", (unsigned long)hr); return 1; }
  FILE* o = fopen(argv[4], "wb"); fwrite(code->v->GetBufferPointer(code), 1, code->v->GetBufferSize(code), o); fclose(o);
  return 0;
}
