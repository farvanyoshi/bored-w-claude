// Runs in every frame, before the page's own scripts where that can be had
// (see `refuse_passkeys` in cdp.rs). A passkey request would
// wait for a window of Chromium's that is never shown here, so it is refused at
// once, as if the user had cancelled, and the page is told that there is no
// authenticator. Passwords and other credentials are left alone.
(() => {
  const refused = () => new DOMException('cellsurf has no passkey support', 'NotAllowedError');
  const answer = (object, name, apply) => {
    if (object?.[name]) object[name] = new Proxy(object[name], { apply });
  };
  for (const name of ['create', 'get']) {
    answer(window.CredentialsContainer?.prototype, name, (f, self, args) => {
      const options = args[0];
      if (!options?.publicKey) return Reflect.apply(f, self, args);
      const signal = options.signal;
      if (signal?.aborted) return Promise.reject(signal.reason);
      // (an autofill request waits until a passkey is picked: there are none)
      if (name === 'get' && options.mediation === 'conditional') {
        return new Promise((_, reject) => {
          signal?.addEventListener('abort', () => reject(signal.reason));
        });
      }
      return Promise.reject(refused());
    });
  }
  const type = window.PublicKeyCredential;
  const no = () => Promise.resolve(false);
  answer(type, 'isUserVerifyingPlatformAuthenticatorAvailable', no);
  answer(type, 'isConditionalMediationAvailable', no);
  answer(type, 'getClientCapabilities', async (f, self, args) => {
    const all = await Reflect.apply(f, self, args);
    for (const name of ['conditionalCreate', 'conditionalGet', 'hybridTransport', 'immediateGet',
      'passkeyPlatformAuthenticator', 'userVerifyingPlatformAuthenticator']) {
      if (name in all) all[name] = false;
    }
    return all;
  });
})();
