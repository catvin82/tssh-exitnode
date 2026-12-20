// Entry point for the embedded token form served (HTTP 401) when WEBUI_TOKEN
// is configured and the request had no valid `Authorization: Bearer` header.
// Browsers cannot attach that header to a typed URL, so the form fetches `/`
// with the bearer token, stores it in sessionStorage and swaps in the page.

import { fetchProtectedPage } from "./api";
import { clearToken, loadToken, saveToken } from "./token";

const form = document.getElementById("login") as HTMLFormElement | null;
const input = document.getElementById("token") as HTMLInputElement | null;
const errorBox = document.getElementById("error");
const submit = document.getElementById("submit") as HTMLButtonElement | null;

function showError(message: string): void {
  if (errorBox) {
    errorBox.textContent = message;
  }
}

function openWith(token: string): void {
  if (submit) {
    submit.disabled = true;
  }
  showError("");
  fetchProtectedPage(token).then(
    (html) => {
      saveToken(token);
      document.open();
      document.write(html);
      document.close();
    },
    (failure: unknown) => {
      clearToken();
      if (submit) {
        submit.disabled = false;
      }
      const message = failure instanceof Error ? failure.message : String(failure);
      showError("Could not open the status page: " + message);
    },
  );
}

if (input) {
  input.value = loadToken();
  if (input.value) {
    openWith(input.value);
  }
}

if (form && input) {
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const token = input.value.trim();
    if (!token) {
      showError("Token must not be empty.");
      return;
    }
    openWith(token);
  });
}
