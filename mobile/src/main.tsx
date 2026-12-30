import { mount } from "nsh";
import { App } from "./app";
import { dial } from "./channel";

mount(() => App(dial));
