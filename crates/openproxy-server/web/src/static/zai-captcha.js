(function () {
  const params = new URLSearchParams(window.location.search);
  const region = params.get("region") || "ga";
  const prefix = params.get("prefix") || "sq51tr";
  const sceneId = params.get("scene_id") || "18vhnjxl";
  const nonce = params.get("nonce") || "";
  const statusEl = document.getElementById("captcha-status");

  function setStatus(text) {
    if (statusEl) statusEl.textContent = text;
  }

  function postToParent(payload) {
    if (window.parent && window.parent !== window) {
      window.parent.postMessage(Object.assign({ nonce: nonce }, payload), "*");
    }
  }

  if (!nonce) {
    setStatus("Missing verification nonce.");
    postToParent({ type: "zai_captcha_error", message: "Missing verification nonce" });
    return;
  }

  let pendingResolve = null;

  window.addEventListener("message", function (event) {
    if (event.source !== window.parent) return;
    const data = event.data;
    if (!data || data.nonce !== nonce) return;
    if (data.type === "zai_captcha_result" && typeof pendingResolve === "function") {
      const resolve = pendingResolve;
      pendingResolve = null;
      const ok = Boolean(data.ok);
      resolve({ captchaResult: ok, bizResult: ok });
    }
  });

  window.AliyunCaptchaConfig = { region: region, prefix: prefix };
  setStatus("Loading verification slider...");

  const script = document.createElement("script");
  script.src = "https://o.alicdn.com/captcha-frontend/aliyunCaptcha/AliyunCaptcha.js";
  script.onload = function () {
    if (typeof window.initAliyunCaptcha !== "function") {
      setStatus("Verification SDK unavailable.");
      postToParent({ type: "zai_captcha_error", message: "initAliyunCaptcha is not available" });
      return;
    }

    let initialized = false;
    window.initAliyunCaptcha({
      SceneId: sceneId,
      mode: "popup",
      element: "#captcha-element",
      button: "#captcha-trigger",
      slideStyle: { width: 320, height: 40 },
      language: "cn",
      captchaVerifyCallback: function (verifyValue) {
        return new Promise(function (resolveCaptcha) {
          pendingResolve = resolveCaptcha;
          postToParent({ type: "zai_captcha_verify", verifyParam: verifyValue });
        });
      },
      getInstance: function () {
        initialized = true;
        setStatus("");
        postToParent({ type: "zai_captcha_ready" });
        setTimeout(function () {
          const trigger = document.getElementById("captcha-trigger");
          if (trigger) trigger.click();
        }, 50);
      },
      onError: function () {
        if (!initialized) {
          setStatus("Verification SDK initialization failed.");
          postToParent({
            type: "zai_captcha_error",
            message: "Aliyun Captcha SDK initialization error",
          });
        }
      },
    });
  };
  script.onerror = function () {
    setStatus("Failed to load verification SDK.");
    postToParent({ type: "zai_captcha_error", message: "Failed to load Aliyun Captcha SDK" });
  };
  document.head.appendChild(script);
})();
