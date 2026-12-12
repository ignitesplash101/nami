import "@testing-library/jest-dom/vitest";
import { configure } from "@testing-library/react";

// Lazy-loaded React.lazy chunks cold-transform under parallel Vitest workers on
// Windows/CI; 5s eliminates 1s findBy* flakes without weakening assertions.
configure({ asyncUtilTimeout: 5000 });

