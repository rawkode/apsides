import type { DeploymentDefinition } from "./model.ts";
import type { ResourceRef } from "./runtime.ts";

/** The resource contract a Deployment middleware can operate on. */
export interface DeploymentResource {
  readonly kind: "Deployment";
  readonly spec: DeploymentDefinition["spec"];
}

/** A compiler-reserved physical resource; names cannot be allocated at runtime. */
export interface DeploymentVariant {
  readonly id: string;
  readonly name: string;
  readonly revision: string;
  /** Overrides are applied to the complete reviewed template, never as a partial SSA. */
  apply(overrides?: { readonly replicas?: number }): Promise<void>;
  ready(): Promise<void>;
}

export interface DeploymentTarget {
  readonly replicas: number;
  /** Keys must be string literals so compilation can reserve the complete resource set. */
  variants<const Keys extends readonly string[]>(...keys: Keys): { readonly [Index in keyof Keys]: DeploymentVariant };
}

export interface ServiceHandle {
  /** An absent target means bootstrap; an unknown or ambiguous target is an error. */
  target(candidates: readonly DeploymentVariant[]): Promise<DeploymentVariant | undefined>;
  /** Rechecks the applied UID/generation and requires at least one ready, available replica. */
  routeTo(target: DeploymentVariant): Promise<void>;
}

export interface MiddlewareResponse {
  readonly ok: boolean;
  readonly status: number;
  json(): Promise<unknown>;
  text(): Promise<string>;
}

export type MiddlewareConfig<Config> = Config extends ResourceRef ? Config
  : Config extends readonly unknown[] ? { readonly [Index in keyof Config]: MiddlewareConfig<Config[Index]> }
  : Config extends object ? { readonly [Key in keyof Config]: MiddlewareConfig<Config[Key]> }
  : Config;

declare const middlewareConfigType: unique symbol;

export interface MiddlewareContext<Resource, Config> {
  readonly target: Resource extends DeploymentResource ? DeploymentTarget : never;
  readonly config: MiddlewareConfig<Config>;
  /** Type inference witness only; the engine does not materialize this property. */
  readonly [middlewareConfigType]?: Config;
  resource(reference: ResourceRef<"Service">): ServiceHandle;
  /** Runtime validation bounds the duration; replay retains the original deadline. */
  sleep(milliseconds: number): Promise<void>;
  fetch(url: string): Promise<MiddlewareResponse>;
}

export type Middleware<Resource, Config> = (context: MiddlewareContext<Resource, Config>) => Promise<void>;

export type DeploymentMiddleware<Config> = Middleware<DeploymentResource, Config>;
