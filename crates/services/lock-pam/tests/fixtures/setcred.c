/* records the flags of every pam_setcred to the file named by its first argument; with the
   argument "fail" as the second, setcred fails */
#include <stdio.h>
#include <string.h>
int pam_sm_authenticate(void *pamh, int flags, int argc, const char **argv) { return 0; }
int pam_sm_setcred(void *pamh, int flags, int argc, const char **argv) {
  if (argc < 1) return 4;
  FILE *f = fopen(argv[0], "a");
  if (!f) return 4;
  fprintf(f, "%d\n", flags);
  fclose(f);
  return argc > 1 && strcmp(argv[1], "fail") == 0 ? 17 : 0;
}
