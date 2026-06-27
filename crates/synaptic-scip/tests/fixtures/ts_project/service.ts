// service.ts — imports and uses User class from user.ts
import { User } from "./user";

export class UserService {
  private users: User[] = [];

  add(id: number, name: string): User {
    const user = new User(id, name);
    this.users.push(user);
    return user;
  }

  greetFirst(): string {
    if (this.users.length === 0) {
      return "No users";
    }
    return this.users[0].greet();
  }
}
