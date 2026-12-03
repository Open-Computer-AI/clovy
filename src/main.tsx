import { createRoot } from "react-dom/client";
import { Mossline } from "./mossline/App";
import "./styles/app.css";
import "./mossline/mossline.css";

const container = document.getElementById("root");
if (!container) throw new Error("Mossline root is missing");
createRoot(container).render(<Mossline />);
