/* a fake second factor: asks "Code: " (hidden) and accepts 123456 */
#include <stdlib.h>
#include <string.h>
struct pam_message { int msg_style; const char *msg; };
struct pam_response { char *resp; int resp_retcode; };
struct pam_conv { int (*conv)(int, const struct pam_message **, struct pam_response **, void *); void *appdata_ptr; };
extern int pam_get_item(const void *pamh, int item_type, const void **item);
int pam_sm_authenticate(void *pamh, int flags, int argc, const char **argv) {
  const void *c = 0;
  if (pam_get_item(pamh, 5, &c) != 0 || !c) return 4;
  const struct pam_conv *conv = c;
  struct pam_message m = {1, "Code: "};
  const struct pam_message *ms = &m;
  struct pam_response *r = 0;
  if (conv->conv(1, &ms, &r, conv->appdata_ptr) != 0 || !r || !r->resp) return 7;
  int ok = strcmp(r->resp, "123456") == 0;
  free(r->resp); free(r);
  return ok ? 0 : 7;
}
int pam_sm_setcred(void *pamh, int flags, int argc, const char **argv) { return 0; }
