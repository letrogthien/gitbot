import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import { NotificationPopupWindow } from "./NotificationPopupWindow";
import "./styles.css";

const params = new URLSearchParams(window.location.search);
const isPopupWindow = params.get("window") === "popup";

if (isPopupWindow) {
  document.documentElement.classList.add("popup-mode");
  document.body.classList.add("popup-mode");
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    {isPopupWindow ? <NotificationPopupWindow /> : <App />}
  </React.StrictMode>
);
