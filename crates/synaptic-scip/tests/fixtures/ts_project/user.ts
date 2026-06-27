// user.ts — defines a User class with methods
export interface IUser {
  id: number;
  name: string;
}

export class User implements IUser {
  constructor(public id: number, public name: string) {}

  greet(): string {
    return `Hello, ${this.name}`;
  }

  format(): string {
    return this.greet() + ` (${this.id})`;
  }
}
